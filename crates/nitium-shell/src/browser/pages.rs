//! Built-in pages and popovers: bookmarks, history, and markdown notes.

use std::collections::HashSet;
use std::sync::Arc;

use nitium_webview::controls::TabId;
use nitium_core::input::{self, InternalPage};
use nitium_store::notes;
use nitium_store::thumbnails;
use nitium_core::time::format_relative_timestamp;
use nitium_core::unix_now;
use slint::{Global, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::{
    BookmarkCollectionRow, BookmarkItem, BookmarkTagRow, HistoryItem, NoteItem, StartSiteItem,
    SuggestionInfo,
};

use super::{BrowserApp, NOTE_AUTOSAVE_DEBOUNCE};

fn format_timestamp(unix_secs: u64) -> String {
    format_relative_timestamp(unix_secs, unix_now())
}

/// Collapses multi-paragraph newlines and excess whitespace into a single clean snippet
/// capped at `max_chars` characters so bookmark cards never overflow vertically.
fn summarize_snippet(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut last_space = true;
    for ch in text.chars() {
        let is_ws = ch.is_whitespace();
        if is_ws {
            if !last_space {
                if count + 1 >= max_chars {
                    out.push('…');
                    return out;
                }
                out.push(' ');
                count += 1;
                last_space = true;
            }
        } else {
            if count >= max_chars {
                out.push('…');
                return out;
            }
            out.push(ch);
            count += 1;
            last_space = false;
        }
    }
    out.trim_end().to_string()
}

impl BrowserApp {
    // -- Bookmarks and suggestions -------------------------------------------

    pub(super) fn save_bookmarks(&self) {
        if let Some(profile) = &self.profile {
            if let Err(err) = self.bookmarks.borrow().save(profile) {
                eprintln!("nitium: cannot save pages.ctmt: {err}");
            }
            if let Err(err) = self.bookmark_tree.borrow().save(profile) {
                eprintln!("nitium: cannot save bookmarks.tmt: {err}");
            }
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
        let added = {
            let mut bm = self.bookmarks.borrow_mut();
            if bm.get(&url).is_none() {
                bm.add(&url, &page_title, unix_now());
                true
            } else {
                false
            }
        };
        if added {
            self.bookmark_tree.borrow_mut().add_url(&url, None);
            self.save_bookmarks();
        }
        self.open_bookmark_popover_for_url(&url);
        self.sync_active(false);
        self.rebuild_tabs_model();
    }

    pub(super) fn open_bookmark_popover_for_url(&self, url: &str) {
        let bookmark = self.bookmarks.borrow().get(url).cloned();
        let Some(bm) = bookmark else {
            return;
        };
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
            self.bookmark_tree.borrow_mut().remove_url(&url);
            self.thumbnails.remove(&url);
            self.thumbnail_images.borrow_mut().remove(&url);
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
        let added = self
            .bookmarks
            .borrow_mut()
            .toggle(&url, &title, unix_now());
        if added {
            self.bookmark_tree.borrow_mut().add_url(&url, None);
        } else {
            self.bookmark_tree.borrow_mut().remove_url(&url);
            self.thumbnails.remove(&url);
            self.thumbnail_images.borrow_mut().remove(&url);
        }
        self.save_bookmarks();
        self.sync_active(false);
        if let Some(browser) = self.browser()
            && browser.get_active_page() == InternalPage::Bookmarks.id()
            && let Some(library) = self.library()
        {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }


    // -- Bookmarks page (Raindrop-style) ------------------------------------

    pub(super) fn filter_bookmarks(&self, query: &str) {
        self.populate_bookmarks(query);
    }

    pub(super) fn select_bookmark_collection(&self, path: &str) {
        let Some(library) = self.library() else {
            return;
        };
        library.set_active_bookmark_collection(path.into());
        library.set_active_bookmark_tag("".into());
        let filter = library.get_bookmarks_filter();
        self.populate_bookmarks(filter.as_str());
    }

    pub(super) fn select_bookmark_tag(&self, tag: &str) {
        let Some(library) = self.library() else {
            return;
        };
        let current = library.get_active_bookmark_tag();
        if current.as_str() == tag {
            library.set_active_bookmark_tag("".into());
        } else {
            library.set_active_bookmark_tag(tag.into());
        }
        let filter = library.get_bookmarks_filter();
        self.populate_bookmarks(filter.as_str());
    }

    pub(super) fn set_bookmarks_view_mode(&self, mode: &str) {
        if let Some(library) = self.library() {
            let normalized = if mode == "list" { "list" } else { "grid" };
            library.set_bookmarks_view_mode(normalized.into());
        }
    }

    pub(super) fn set_bookmarks_sort(&self, sort: &str) {
        let Some(library) = self.library() else {
            return;
        };
        let normalized = match sort {
            "oldest" => "oldest",
            "title" => "title",
            _ => "newest",
        };
        library.set_bookmarks_sort(normalized.into());
        let filter = library.get_bookmarks_filter();
        self.populate_bookmarks(filter.as_str());
    }

    pub(super) fn toggle_bookmark_collection(&self, path: &str) {
        {
            let mut collapsed = self.collapsed_collections.borrow_mut();
            if !collapsed.remove(path) {
                collapsed.insert(path.to_string());
            }
        }
        if let Some(library) = self.library() {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn create_bookmark_collection(&self, parent_path: &str, name: &str) {
        let parent = {
            let t = parent_path.trim();
            if t.is_empty() { None } else { Some(t) }
        };
        let created = self
            .bookmark_tree
            .borrow_mut()
            .create_collection(parent, name);
        if created.is_none() {
            return;
        }
        if let Some(p) = parent {
            self.collapsed_collections.borrow_mut().remove(p);
        }
        self.save_bookmarks();
        if let Some(library) = self.library() {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn rename_bookmark_collection(&self, path: &str, new_name: &str) {
        if !self
            .bookmark_tree
            .borrow_mut()
            .rename_collection(path, new_name)
        {
            return;
        }
        self.save_bookmarks();
        if let Some(library) = self.library() {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn delete_bookmark_collection(&self, path: &str) {
        if !self.bookmark_tree.borrow_mut().delete_collection(path) {
            return;
        }
        self.save_bookmarks();
        if let Some(library) = self.library() {
            if library.get_active_bookmark_collection().as_str() == path {
                library.set_active_bookmark_collection("".into());
            }
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn move_bookmark_collection(&self, src_path: &str, dest_parent: &str) {
        let dest = {
            let t = dest_parent.trim();
            if t.is_empty() { None } else { Some(t) }
        };
        let Some(new_path) = self
            .bookmark_tree
            .borrow_mut()
            .move_collection(src_path, dest)
        else {
            return;
        };
        if let Some(p) = dest {
            self.collapsed_collections.borrow_mut().remove(p);
        }
        self.save_bookmarks();
        if let Some(library) = self.library() {
            if library.get_active_bookmark_collection().as_str() == src_path {
                library.set_active_bookmark_collection(new_path.into());
            }
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn move_bookmark_to_collection(&self, url: &str, dest_collection: &str) {
        let dest = match dest_collection.trim() {
            "" | "__unsorted__" => None,
            other => Some(other),
        };
        if !self.bookmark_tree.borrow_mut().move_url(url, dest) {
            return;
        }
        if let Some(p) = dest {
            self.collapsed_collections.borrow_mut().remove(p);
        }
        self.save_bookmarks();
        if let Some(library) = self.library() {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn populate_bookmarks(&self, query: &str) {
        let Some(library) = self.library() else {
            return;
        };
        let b = self.bookmarks.borrow();
        let tree = self.bookmark_tree.borrow();

        let active_col = library.get_active_bookmark_collection().to_string();
        let active_tag = library.get_active_bookmark_tag().to_string();
        let sort_mode = library.get_bookmarks_sort().to_string();

        library.set_bookmarks_total_count(b.len() as i32);
        library.set_bookmarks_unsorted_count(tree.unsorted_count() as i32);

        // Populate collection tree rows (hiding descendants of collapsed collections).
        let collapsed = self.collapsed_collections.borrow();
        let mut col_rows = Vec::new();
        for entry in tree.collection_entries() {
            let mut hidden = false;
            let mut prefix = String::new();
            let segs: Vec<&str> = entry.path.split('/').collect();
            for ancestor in &segs[..segs.len().saturating_sub(1)] {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(ancestor);
                if collapsed.contains(&prefix) {
                    hidden = true;
                    break;
                }
            }
            if hidden {
                continue;
            }
            col_rows.push(BookmarkCollectionRow {
                collapsed: collapsed.contains(&entry.path),
                selected: active_col == entry.path,
                path: entry.path.into(),
                name: entry.name.into(),
                depth: entry.depth as i32,
                count: entry.count as i32,
            });
        }
        library.set_bookmark_collections(ModelRc::new(VecModel::from(col_rows)));

        // Populate tags sidebar.
        let tag_rows: Vec<BookmarkTagRow> = b
            .tags_with_counts()
            .into_iter()
            .map(|(tag, count)| BookmarkTagRow {
                selected: active_tag == tag,
                tag: tag.into(),
                count: count as i32,
            })
            .collect();
        library.set_bookmark_tags(ModelRc::new(VecModel::from(tag_rows)));

        // Select candidate URLs based on active collection.
        let allowed_urls: Option<HashSet<String>> = match active_col.as_str() {
            "" => None,
            "__unsorted__" => Some(tree.unsorted_urls().into_iter().collect()),
            path => Some(tree.urls_in_collection(path).into_iter().collect()),
        };

        let q = query.trim().to_lowercase();
        let mut matched: Vec<(&nitium_store::bookmarks::Bookmark, Option<nitium_store::thumbnails::CachedPreview>)> = b
            .iter()
            .filter(|bm| {
                if let Some(ref set) = allowed_urls
                    && !set.contains(&bm.url)
                {
                    return false;
                }
                if !active_tag.is_empty() && !bm.tags.iter().any(|t| t == &active_tag) {
                    return false;
                }
                true
            })
            .filter_map(|bm| {
                let preview = self.thumbnails.get(&bm.url);
                if !q.is_empty() {
                    let og_desc = preview
                        .as_ref()
                        .map(|p| p.og_description.as_str())
                        .unwrap_or("");
                    let hay_match = bm.title.to_lowercase().contains(&q)
                        || bm.url.to_lowercase().contains(&q)
                        || bm
                            .note
                            .as_deref()
                            .is_some_and(|n| n.to_lowercase().contains(&q))
                        || bm.tags.iter().any(|t| t.to_lowercase().contains(&q))
                        || og_desc.to_lowercase().contains(&q);
                    if !hay_match {
                        return None;
                    }
                }
                Some((bm, preview))
            })
            .collect();

        match sort_mode.as_str() {
            "oldest" => matched.sort_by(|a, b| a.0.added.cmp(&b.0.added).then_with(|| a.0.url.cmp(&b.0.url))),
            "title" => matched.sort_by(|a, b| {
                a.0.title
                    .to_lowercase()
                    .cmp(&b.0.title.to_lowercase())
                    .then_with(|| a.0.url.cmp(&b.0.url))
            }),
            _ => matched.sort_by(|a, b| b.0.added.cmp(&a.0.added).then_with(|| a.0.url.cmp(&b.0.url))),
        }

        let mut to_fetch = Vec::new();
        let mut items = Vec::with_capacity(matched.len());
        for (entry, preview) in matched {
            let parsed_url = url::Url::parse(&entry.url).ok();
            let domain = parsed_url
                .as_ref()
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_default();
            let description = preview
                .as_ref()
                .map(|p| summarize_snippet(&p.og_description, 120))
                .unwrap_or_default();
            let note_snippet = entry
                .note
                .as_deref()
                .map(|n| summarize_snippet(n, 120))
                .unwrap_or_default();
            let thumb_img = self.decode_cached_thumbnail(&entry.url, preview.as_ref());
            let is_missing_yt_thumb = preview
                .as_ref()
                .is_some_and(|p| p.thumb_bytes.is_none())
                && parsed_url
                    .as_ref()
                    .and_then(thumbnails::extract_youtube_video_id)
                    .is_some();
            if (preview.is_none() || is_missing_yt_thumb) && to_fetch.len() < 8 {
                to_fetch.push(entry.url.clone());
            }
            let favicon = self.resolve_favicon(&entry.url);
            let added_short = entry.added.get(..10).unwrap_or(&entry.added);
            let col_path = tree.collection_of(&entry.url).unwrap_or_default();
            items.push(BookmarkItem {
                url: entry.url.as_str().into(),
                title: summarize_snippet(&entry.title, 80).into(),
                domain: domain.into(),
                description: description.into(),
                note: note_snippet.into(),
                tags_label: entry.tags.join(" · ").into(),
                added_label: added_short.into(),
                collection_path: col_path.into(),
                has_thumbnail: thumb_img.is_some(),
                thumbnail: thumb_img.unwrap_or_default(),
                has_favicon: favicon.is_some(),
                favicon: favicon.unwrap_or_default(),
            });
        }
        library.set_bookmarks_list(ModelRc::new(VecModel::from(items)));

        if !to_fetch.is_empty() {
            self.spawn_thumbnail_fetches(to_fetch);
        }
    }

    fn decode_cached_thumbnail(
        &self,
        url: &str,
        preview: Option<&nitium_store::thumbnails::CachedPreview>,
    ) -> Option<Image> {
        if let Some(cached) = self.thumbnail_images.borrow().get(url) {
            return cached.clone();
        }
        let bytes = preview?.thumb_bytes.as_deref()?;
        let decoded = image::load_from_memory(bytes).ok()?.to_rgba8();
        let (w, h) = decoded.dimensions();
        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(decoded.as_raw(), w, h);
        let img = Image::from_rgba8(buf);
        self.thumbnail_images
            .borrow_mut()
            .insert(url.to_string(), Some(img.clone()));
        Some(img)
    }

    fn spawn_thumbnail_fetches(&self, urls: Vec<String>) {
        let pending: Vec<String> = {
            let mut fetching = self
                .thumbnail_fetching
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            urls.into_iter()
                .filter(|u| fetching.insert(u.clone()))
                .collect()
        };
        if pending.is_empty() {
            return;
        }
        let Some(library) = self.library() else {
            return;
        };
        let weak_lib = library.as_weak();
        let cache = self.thumbnails.clone();
        let fetching = Arc::clone(&self.thumbnail_fetching);

        std::thread::spawn(move || {
            for url in pending {
                let preview = thumbnails::fetch_preview_blocking(&url);
                cache.put(&url, &preview);
                fetching
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&url);
                let w = weak_lib.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(lib) = w.upgrade() {
                        let q = lib.get_bookmarks_filter();
                        lib.invoke_filter_bookmarks(q);
                    }
                });
            }
        });
    }

    pub(super) fn open_bookmark(&self, url: &str) {
        self.navigate(url);
    }

    pub(super) fn open_bookmark_new_tab(&self, url: &str) {
        self.open_tab(url, true);
    }

    // -- Start page (blank / new tab) ---------------------------------------

    pub(super) fn populate_start_page(&self) {
        let Some(library) = self.library() else {
            return;
        };

        // Top sites (up to 8 unique hosts by visit count)
        let top_sites: Vec<StartSiteItem> = self
            .history
            .borrow()
            .top_sites(8)
            .into_iter()
            .map(|entry| {
                let domain = url::Url::parse(&entry.url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_string))
                    .unwrap_or_default();
                let title = if entry.title.trim().is_empty() {
                    domain.clone()
                } else {
                    summarize_snippet(&entry.title, 36)
                };
                let favicon = self.resolve_favicon(&entry.url);
                StartSiteItem {
                    url: entry.url.into(),
                    title: title.into(),
                    domain: domain.into(),
                    has_favicon: favicon.is_some(),
                    favicon: favicon.unwrap_or_default(),
                }
            })
            .collect();
        library.set_start_top_sites(ModelRc::new(VecModel::from(top_sites)));

        // Recent notes (up to 4)
        let recent_notes: Vec<NoteItem> = self
            .notes
            .borrow()
            .search("")
            .into_iter()
            .take(4)
            .map(|n| NoteItem {
                id: n.id.as_str().into(),
                title: n.display_title().into(),
                preview: summarize_snippet(&n.preview(), 72).into(),
                date_label: notes::format_display_date(n.updated_at).into(),
            })
            .collect();
        library.set_start_recent_notes(ModelRc::new(VecModel::from(recent_notes)));

        // Recent bookmarks (up to 4, newest first)
        let b = self.bookmarks.borrow();
        let mut recent_bms: Vec<_> = b.iter().collect();
        recent_bms.sort_by(|a, b| b.added.cmp(&a.added));
        let recent_bookmarks: Vec<BookmarkItem> = recent_bms
            .into_iter()
            .take(4)
            .map(|entry| {
                let domain = url::Url::parse(&entry.url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_string))
                    .unwrap_or_default();
                let favicon = self.resolve_favicon(&entry.url);
                BookmarkItem {
                    url: entry.url.as_str().into(),
                    title: summarize_snippet(&entry.title, 56).into(),
                    domain: domain.into(),
                    description: Default::default(),
                    note: entry
                        .note
                        .as_deref()
                        .map(|n| summarize_snippet(n, 64))
                        .unwrap_or_default()
                        .into(),
                    tags_label: entry.tags.join(" · ").into(),
                    added_label: entry.added.get(..10).unwrap_or(&entry.added).into(),
                    collection_path: Default::default(),
                    has_thumbnail: false,
                    thumbnail: Default::default(),
                    has_favicon: favicon.is_some(),
                    favicon: favicon.unwrap_or_default(),
                }
            })
            .collect();
        library.set_start_recent_bookmarks(ModelRc::new(VecModel::from(recent_bookmarks)));

        library.set_start_query("".into());
        library.set_start_suggestion_index(-1);
        library.set_start_suggestions(ModelRc::new(VecModel::<SuggestionInfo>::default()));
    }

    pub(super) fn filter_start_suggestions(&self, query: &str) {
        let Some(library) = self.library() else {
            return;
        };
        let suggestions = self.suggestions_for(query);
        library.set_start_suggestions(ModelRc::new(VecModel::from(suggestions)));
        library.set_start_suggestion_index(-1);
    }

    pub(super) fn remove_bookmark(&self, url: &str) {
        self.bookmarks.borrow_mut().remove(url);
        self.bookmark_tree.borrow_mut().remove_url(url);
        self.thumbnails.remove(url);
        self.thumbnail_images.borrow_mut().remove(url);
        self.save_bookmarks();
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
