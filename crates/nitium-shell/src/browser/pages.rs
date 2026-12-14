//! Built-in pages and popovers: bookmarks, history, and markdown notes.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nitium_webview::controls::TabId;
use nitium_core::input::{self, InternalPage};
use nitium_store::notes;
use nitium_store::thumbnails;
use nitium_store::workspaces::PinnedTreeEntry;
use nitium_core::time::format_relative_timestamp;
use nitium_core::unix_now;
use slint::{Global, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::{
    BookmarkCollectionRow, BookmarkItem, BookmarkTagRow, BookmarkWorkspaceRow, HistoryItem,
    NoteItem, StartSiteItem, SuggestionInfo,
};

use super::{BrowserApp, NOTE_AUTOSAVE_DEBOUNCE};

fn format_timestamp(unix_secs: u64) -> String {
    format_relative_timestamp(unix_secs, unix_now())
}

/// Parses a Bookmarks sidebar workspace selection key:
/// - `"ws:<workspace_id>"` -> `Some((workspace_id, None))`
/// - `"ws:<workspace_id>/<folder_path>"` -> `Some((workspace_id, Some(folder_path)))`
fn parse_workspace_key(key: &str) -> Option<(&str, Option<&str>)> {
    let rest = key.strip_prefix("ws:")?;
    if rest.is_empty() {
        return None;
    }
    match rest.split_once('/') {
        Some((ws_id, folder)) if !ws_id.is_empty() && !folder.is_empty() => {
            Some((ws_id, Some(folder)))
        }
        Some((ws_id, _)) if !ws_id.is_empty() => Some((ws_id, None)),
        None => Some((rest, None)),
        _ => None,
    }
}

fn estimate_masonry_card_height(item: &BookmarkItem, show_thumbnails: bool) -> f32 {
    let mut h = 76.0_f32;
    if show_thumbnails && item.has_thumbnail {
        let thumb_h = if item.thumb_width > 0 && item.thumb_height > 0 {
            (240.0 * (item.thumb_height as f32 / item.thumb_width as f32)).clamp(96.0, 320.0)
        } else {
            140.0
        };
        h += thumb_h;
    }
    let title_chars = item.title.chars().count().max(1) as f32;
    h += (title_chars / 26.0).ceil().clamp(1.0, 3.0) * 20.0;
    let body = if !item.note.is_empty() {
        item.note.as_str()
    } else {
        item.description.as_str()
    };
    if !body.is_empty() {
        let body_chars = body.chars().count() as f32;
        h += (body_chars / 34.0).ceil().clamp(1.0, 5.0) * 17.0 + 6.0;
    }
    if !item.tags_label.is_empty() {
        h += 22.0;
    }
    h
}

fn build_masonry_columns(
    items: &[BookmarkItem],
    col_count: usize,
    show_thumbnails: bool,
) -> ModelRc<ModelRc<BookmarkItem>> {
    let cols = col_count.clamp(1, 8);
    let mut columns: Vec<Vec<BookmarkItem>> = vec![Vec::new(); cols];
    let mut heights: Vec<f32> = vec![0.0; cols];

    for item in items {
        let mut best_col = 0usize;
        let mut best_h = heights[0];
        for (idx, &h) in heights.iter().enumerate().skip(1) {
            if h < best_h {
                best_h = h;
                best_col = idx;
            }
        }
        heights[best_col] += estimate_masonry_card_height(item, show_thumbnails);
        columns[best_col].push(item.clone());
    }

    let col_models: Vec<ModelRc<BookmarkItem>> = columns
        .into_iter()
        .map(|col| ModelRc::new(VecModel::from(col)))
        .collect();
    ModelRc::new(VecModel::from(col_models))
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
        let (title, note, tags) = if let Some(bm) = self.bookmarks.borrow().get(url).cloned() {
            (bm.title, bm.note.unwrap_or_default(), bm.tags.join(", "))
        } else {
            let ws_meta = self.library().and_then(|lib| {
                let active_col = lib.get_active_bookmark_collection();
                let (ws_id, _) = parse_workspace_key(active_col.as_str())?;
                let workspaces = self.workspaces.borrow();
                let ws = workspaces.get(ws_id)?;
                ws.pinned_meta(url).map(|(t, n)| {
                    (
                        t.unwrap_or(url).to_string(),
                        n.unwrap_or("").to_string(),
                    )
                })
            });
            let (t, n) = ws_meta.unwrap_or_else(|| (url.to_string(), String::new()));
            (t, n, String::new())
        };
        if let Some(library) = self.library() {
            library.set_bookmark_popover_url(url.into());
            library.set_bookmark_popover_title(title.as_str().into());
            library.set_bookmark_popover_note(note.as_str().into());
            library.set_bookmark_popover_tags(tags.as_str().into());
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
        let added_to_pages = {
            let mut bm = self.bookmarks.borrow_mut();
            let was_missing = bm.get(&url).is_none();
            if was_missing {
                bm.add(&url, title, unix_now());
            } else {
                bm.rename(&url, title);
            }
            bm.set_note(&url, note_opt);
            bm.set_tags(&url, tags);
            was_missing
        };
        if added_to_pages {
            self.bookmark_tree.borrow_mut().add_url(&url, None);
        }
        // If editing while viewing a workspace, also keep workspace-scoped metadata in sync.
        let active_col = browser.get_active_bookmark_collection().to_string();
        if let Some((ws_id, _)) = parse_workspace_key(&active_col) {
            let title_opt = {
                let t = title.trim();
                if t.is_empty() { None } else { Some(t.to_string()) }
            };
            let updated = self
                .workspaces
                .borrow_mut()
                .get_mut(ws_id)
                .is_some_and(|ws| {
                    ws.set_pinned_meta(&url, title_opt, note_opt.map(str::to_string))
                });
            if updated {
                self.save_workspace_file(ws_id);
            }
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
        let normalized = match mode {
            "list" => "list",
            "masonry" => "masonry",
            _ => "grid",
        };
        self.settings.borrow_mut().bookmarks_view_mode = normalized.to_string();
        self.persist_settings("Saved.");
        if let Some(library) = self.library() {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn set_bookmarks_card_size(&self, size: &str) {
        let normalized = match size {
            "small" => "small",
            "large" => "large",
            _ => "medium",
        };
        self.settings.borrow_mut().bookmarks_card_size = normalized.to_string();
        self.persist_settings("Saved.");
        if let Some(library) = self.library() {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn set_bookmarks_show_thumbnails(&self, show: bool) {
        self.settings.borrow_mut().bookmarks_show_thumbnails = show;
        self.persist_settings("Saved.");
        if let Some(library) = self.library() {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn set_bookmarks_masonry_columns(&self, cols: i32) {
        let clamped = cols.clamp(1, 8) as usize;
        if self.masonry_column_count.get() == clamped {
            return;
        }
        self.masonry_column_count.set(clamped);
        if let Some(library) = self.library() {
            let list = library.get_bookmarks_list();
            let items: Vec<BookmarkItem> = list.iter().collect();
            let show_thumbs = library.get_bookmarks_show_thumbnails();
            library.set_bookmark_masonry_columns(build_masonry_columns(
                &items,
                clamped,
                show_thumbs,
            ));
        }
    }

    pub(super) fn toggle_bookmark_workspace(&self, key: &str) {
        {
            let mut collapsed = self.collapsed_bookmark_workspaces.borrow_mut();
            if !collapsed.remove(key) {
                collapsed.insert(key.to_string());
            }
        }
        if let Some(library) = self.library() {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn add_bookmark_to_workspace(&self, url: &str, ws_id: &str, folder_path: &str) {
        let norm_url = input::without_fragment(url).to_string();
        if !input::is_pinnable_url(&norm_url) {
            return;
        }
        let (title, note) = self
            .bookmarks
            .borrow()
            .get(&norm_url)
            .map(|bm| (Some(bm.title.clone()), bm.note.clone()))
            .unwrap_or((None, None));
        let folder = {
            let trimmed = folder_path.trim();
            if trimmed.is_empty() { None } else { Some(trimmed) }
        };

        let (added_new, changed) = {
            let mut workspaces = self.workspaces.borrow_mut();
            let Some(ws) = workspaces.get_mut(ws_id) else {
                return;
            };
            let already = ws.pinned_urls().iter().any(|u| u == &norm_url);
            let added = if !already {
                ws.add_pinned_with_meta(&norm_url, title.clone(), note.clone())
            } else {
                false
            };
            let moved = if folder.is_some() || already {
                ws.move_pinned_to_folder(&norm_url, folder)
            } else {
                false
            };
            (added, added || moved)
        };

        if !changed {
            return;
        }
        self.save_workspace_file(ws_id);

        if added_new {
            let is_active_ws = self.workspaces.borrow().active_id() == ws_id;
            let display_title = title.as_deref().unwrap_or(&norm_url);
            if is_active_ws {
                let already_in_tabs = self
                    .tab_list
                    .borrow()
                    .entries()
                    .iter()
                    .any(|e| e.pinned_home_url.as_deref() == Some(norm_url.as_str()));
                if !already_in_tabs {
                    let lazy_id = self.next_lazy_id();
                    self.tab_list.borrow_mut().push_lazy_pinned(
                        lazy_id,
                        &norm_url,
                        display_title,
                        &norm_url,
                    );
                    if title.is_some() || note.is_some() {
                        self.tab_list
                            .borrow_mut()
                            .set_tab_meta(lazy_id, title.clone(), note.clone());
                    }
                    self.rebuild_tabs_model();
                    self.save_session();
                }
            } else if let Some(list) = self.inactive_tabs.borrow_mut().get_mut(ws_id) {
                let already_in_tabs = list
                    .entries()
                    .iter()
                    .any(|e| e.pinned_home_url.as_deref() == Some(norm_url.as_str()));
                if !already_in_tabs {
                    let lazy_id = self.next_lazy_id();
                    list.push_lazy_pinned(lazy_id, &norm_url, display_title, &norm_url);
                    if title.is_some() || note.is_some() {
                        list.set_tab_meta(lazy_id, title, note);
                    }
                }
                self.save_inactive_session(ws_id);
            }
        } else if self.workspaces.borrow().active_id() == ws_id {
            self.rebuild_tabs_model();
        }

        self.sync_workspaces();
        if let Some(library) = self.library() {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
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
        let norm = input::without_fragment(url).to_string();
        // Ensure workspace-only pinned URLs are added to `pages.ctmt` when dropped on a collection.
        if self.bookmarks.borrow().get(&norm).is_none() {
            let fallback_title = self
                .workspaces
                .borrow()
                .list()
                .iter()
                .find_map(|ws| ws.pinned_meta(&norm).and_then(|(t, _)| t.map(str::to_string)))
                .unwrap_or_else(|| norm.clone());
            self.bookmarks
                .borrow_mut()
                .add(&norm, &fallback_title, unix_now());
        }
        let changed = {
            let mut tree = self.bookmark_tree.borrow_mut();
            if tree.collection_of(&norm).is_some() || tree.unsorted_urls().iter().any(|u| u == &norm)
            {
                tree.move_url(&norm, dest)
            } else {
                tree.add_url(&norm, dest)
            }
        };
        if !changed {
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

        // Populate workspaces tree rows (workspaces + their pinned folders).
        let workspaces = self.workspaces.borrow();
        let active_ws_id = workspaces.active_id();
        let collapsed_ws = self.collapsed_bookmark_workspaces.borrow();
        let mut ws_rows = Vec::new();
        for ws in workspaces.list() {
            let ws_key = format!("ws:{}", ws.id);
            let entries = ws.pinned_tree_entries();
            let mut folder_counts: HashMap<String, usize> = HashMap::new();
            let mut total_ws_bookmarks = 0usize;
            for entry in &entries {
                if let PinnedTreeEntry::Bookmark { folder_path, .. } = entry {
                    total_ws_bookmarks += 1;
                    if let Some(fp) = folder_path {
                        let mut acc = String::new();
                        for seg in fp.split('/') {
                            if !acc.is_empty() {
                                acc.push('/');
                            }
                            acc.push_str(seg);
                            *folder_counts.entry(acc.clone()).or_insert(0) += 1;
                        }
                    }
                }
            }
            let has_folders = entries
                .iter()
                .any(|e| matches!(e, PinnedTreeEntry::Folder { .. }));
            let ws_collapsed = collapsed_ws.contains(&ws_key);
            ws_rows.push(BookmarkWorkspaceRow {
                key: ws_key.as_str().into(),
                workspace_id: ws.id.as_str().into(),
                folder_path: Default::default(),
                name: ws.name.as_str().into(),
                depth: 0,
                count: total_ws_bookmarks as i32,
                is_workspace: true,
                has_children: has_folders,
                collapsed: ws_collapsed,
                selected: active_col == ws_key,
                active_workspace: ws.id == active_ws_id,
            });
            if ws_collapsed {
                continue;
            }
            let folder_paths: HashSet<String> = entries
                .iter()
                .filter_map(|e| match e {
                    PinnedTreeEntry::Folder { path, .. } => Some(path.clone()),
                    _ => None,
                })
                .collect();
            for entry in &entries {
                let PinnedTreeEntry::Folder { path, name, depth } = entry else {
                    continue;
                };
                let mut hidden = false;
                let mut prefix = String::new();
                let segs: Vec<&str> = path.split('/').collect();
                for ancestor in &segs[..segs.len().saturating_sub(1)] {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(ancestor);
                    let anc_key = format!("ws:{}/{}", ws.id, prefix);
                    if collapsed_ws.contains(&anc_key) {
                        hidden = true;
                        break;
                    }
                }
                if hidden {
                    continue;
                }
                let folder_key = format!("ws:{}/{}", ws.id, path);
                let child_prefix = format!("{path}/");
                let has_sub = folder_paths.iter().any(|p| p.starts_with(&child_prefix));
                ws_rows.push(BookmarkWorkspaceRow {
                    key: folder_key.as_str().into(),
                    workspace_id: ws.id.as_str().into(),
                    folder_path: path.as_str().into(),
                    name: name.as_str().into(),
                    depth: (*depth as i32) + 1,
                    count: folder_counts.get(path).copied().unwrap_or(0) as i32,
                    is_workspace: false,
                    has_children: has_sub,
                    collapsed: collapsed_ws.contains(&folder_key),
                    selected: active_col == folder_key,
                    active_workspace: ws.id == active_ws_id,
                });
            }
        }
        library.set_bookmark_workspaces(ModelRc::new(VecModel::from(ws_rows)));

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

        struct DisplayEntry {
            url: String,
            title: String,
            note: Option<String>,
            tags: Vec<String>,
            added: String,
            order: usize,
            preview: Option<nitium_store::thumbnails::CachedPreview>,
        }

        let q = query.trim().to_lowercase();
        let mut matched: Vec<DisplayEntry> = Vec::new();

        if let Some((ws_id, folder_filter)) = parse_workspace_key(&active_col)
            && let Some(ws) = workspaces.get(ws_id)
        {
            library.set_active_bookmark_is_workspace(true);
            let header = match folder_filter {
                Some(fp) => format!("{} / {}", ws.name, fp),
                None => ws.name.clone(),
            };
            library.set_active_bookmark_header_title(header.into());

            let folder_prefix = folder_filter.map(|fp| format!("{fp}/"));
            let mut seen = HashSet::new();
            for (idx, entry) in ws.pinned_tree_entries().into_iter().enumerate() {
                let PinnedTreeEntry::Bookmark {
                    url, folder_path, ..
                } = entry
                else {
                    continue;
                };
                if let Some(fp) = folder_filter {
                    let in_folder = folder_path.as_deref().is_some_and(|p| {
                        p == fp || folder_prefix.as_deref().is_some_and(|pre| p.starts_with(pre))
                    });
                    if !in_folder {
                        continue;
                    }
                }
                if !seen.insert(url.clone()) {
                    continue;
                }
                let bm_meta = b.get(&url);
                let tags = bm_meta.map(|bm| bm.tags.clone()).unwrap_or_default();
                if !active_tag.is_empty() && !tags.iter().any(|t| t == &active_tag) {
                    continue;
                }
                let preview = self.thumbnails.get(&url);
                let (ws_title, ws_note) = ws.pinned_meta(&url).unwrap_or((None, None));
                let title = ws_title
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .or_else(|| bm_meta.map(|bm| bm.title.clone()))
                    .or_else(|| {
                        preview
                            .as_ref()
                            .map(|p| p.og_title.as_str())
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| url.clone());
                let note = ws_note
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .or_else(|| bm_meta.and_then(|bm| bm.note.clone()));
                let added = bm_meta.map(|bm| bm.added.clone()).unwrap_or_default();

                if !q.is_empty() {
                    let og_desc = preview
                        .as_ref()
                        .map(|p| p.og_description.as_str())
                        .unwrap_or("");
                    let hay_match = title.to_lowercase().contains(&q)
                        || url.to_lowercase().contains(&q)
                        || note
                            .as_deref()
                            .is_some_and(|n| n.to_lowercase().contains(&q))
                        || tags.iter().any(|t| t.to_lowercase().contains(&q))
                        || og_desc.to_lowercase().contains(&q);
                    if !hay_match {
                        continue;
                    }
                }
                matched.push(DisplayEntry {
                    url,
                    title,
                    note,
                    tags,
                    added,
                    order: idx,
                    preview,
                });
            }
        } else {
            library.set_active_bookmark_is_workspace(false);
            let header = match active_col.as_str() {
                "" => "All Bookmarks",
                "__unsorted__" => "Unsorted",
                other => other,
            };
            library.set_active_bookmark_header_title(header.into());

            let allowed_urls: Option<HashSet<String>> = match active_col.as_str() {
                "" => None,
                "__unsorted__" => Some(tree.unsorted_urls().into_iter().collect()),
                path => Some(tree.urls_in_collection(path).into_iter().collect()),
            };

            for (idx, bm) in b.iter().enumerate() {
                if let Some(ref set) = allowed_urls
                    && !set.contains(&bm.url)
                {
                    continue;
                }
                if !active_tag.is_empty() && !bm.tags.iter().any(|t| t == &active_tag) {
                    continue;
                }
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
                        continue;
                    }
                }
                matched.push(DisplayEntry {
                    url: bm.url.clone(),
                    title: bm.title.clone(),
                    note: bm.note.clone(),
                    tags: bm.tags.clone(),
                    added: bm.added.clone(),
                    order: idx,
                    preview,
                });
            }
        }
        drop(workspaces);

        match sort_mode.as_str() {
            "oldest" => matched.sort_by(|a, b| {
                a.added
                    .cmp(&b.added)
                    .then_with(|| a.order.cmp(&b.order))
                    .then_with(|| a.url.cmp(&b.url))
            }),
            "title" => matched.sort_by(|a, b| {
                a.title
                    .to_lowercase()
                    .cmp(&b.title.to_lowercase())
                    .then_with(|| a.url.cmp(&b.url))
            }),
            _ => matched.sort_by(|a, b| {
                b.added
                    .cmp(&a.added)
                    .then_with(|| a.order.cmp(&b.order))
                    .then_with(|| a.url.cmp(&b.url))
            }),
        }

        let mut to_fetch = Vec::new();
        let mut items = Vec::with_capacity(matched.len());
        let is_masonry = library.get_bookmarks_view_mode() == "masonry";
        let desc_cap = if is_masonry { 260 } else { 120 };
        let title_cap = if is_masonry { 140 } else { 80 };
        for entry in matched {
            let parsed_url = url::Url::parse(&entry.url).ok();
            let domain = parsed_url
                .as_ref()
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_default();
            let description = entry
                .preview
                .as_ref()
                .map(|p| summarize_snippet(&p.og_description, desc_cap))
                .unwrap_or_default();
            let note_snippet = entry
                .note
                .as_deref()
                .map(|n| summarize_snippet(n, desc_cap))
                .unwrap_or_default();
            let thumb_img = self.decode_cached_thumbnail(&entry.url, entry.preview.as_ref());
            let (thumb_w, thumb_h) = match (&thumb_img, entry.preview.as_ref()) {
                (Some(_), Some(p)) if p.thumb_width > 0 && p.thumb_height > 0 => {
                    (p.thumb_width as i32, p.thumb_height as i32)
                }
                (Some(img), _) => {
                    let s = img.size();
                    (s.width as i32, s.height as i32)
                }
                _ => (0, 0),
            };
            let is_missing_yt_thumb = entry
                .preview
                .as_ref()
                .is_some_and(|p| p.thumb_bytes.is_none())
                && parsed_url
                    .as_ref()
                    .and_then(thumbnails::extract_youtube_video_id)
                    .is_some();
            if (entry.preview.is_none() || is_missing_yt_thumb) && to_fetch.len() < 8 {
                to_fetch.push(entry.url.clone());
            }
            let favicon = self.resolve_favicon(&entry.url);
            let added_short = entry.added.get(..10).unwrap_or(&entry.added);
            let col_path = tree.collection_of(&entry.url).unwrap_or_default();
            items.push(BookmarkItem {
                url: entry.url.as_str().into(),
                title: summarize_snippet(&entry.title, title_cap).into(),
                domain: domain.into(),
                description: description.into(),
                note: note_snippet.into(),
                tags_label: entry.tags.join(" · ").into(),
                added_label: added_short.into(),
                collection_path: col_path.into(),
                has_thumbnail: thumb_img.is_some(),
                thumbnail: thumb_img.unwrap_or_default(),
                thumb_width: thumb_w,
                thumb_height: thumb_h,
                has_favicon: favicon.is_some(),
                favicon: favicon.unwrap_or_default(),
            });
        }
        let show_thumbs = library.get_bookmarks_show_thumbnails();
        let masonry_cols = build_masonry_columns(&items, self.masonry_column_count.get(), show_thumbs);
        library.set_bookmarks_list(ModelRc::new(VecModel::from(items)));
        library.set_bookmark_masonry_columns(masonry_cols);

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
                    thumb_width: 0,
                    thumb_height: 0,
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
        // When viewing a workspace, removing an item unpins it from that workspace only
        // without deleting the bookmark from `pages.ctmt` / Collections.
        if let Some(library) = self.library() {
            let active_col = library.get_active_bookmark_collection().to_string();
            if let Some((ws_id, _)) = parse_workspace_key(&active_col) {
                let norm = input::without_fragment(url);
                let removed = self
                    .workspaces
                    .borrow_mut()
                    .get_mut(ws_id)
                    .is_some_and(|ws| ws.remove_pinned(norm));
                if removed {
                    self.save_workspace_file(ws_id);
                    let is_active_ws = self.workspaces.borrow().active_id() == ws_id;
                    if is_active_ws {
                        let tab_id = self
                            .tab_list
                            .borrow()
                            .entries()
                            .iter()
                            .find(|e| e.pinned_home_url.as_deref() == Some(norm))
                            .map(|e| e.id);
                        if let Some(id) = tab_id {
                            self.tab_list.borrow_mut().toggle_pin(id);
                            self.rebuild_tabs_model();
                            self.save_session();
                        }
                    } else if let Some(list) = self.inactive_tabs.borrow_mut().get_mut(ws_id) {
                        let tab_id = list
                            .entries()
                            .iter()
                            .find(|e| e.pinned_home_url.as_deref() == Some(norm))
                            .map(|e| e.id);
                        if let Some(id) = tab_id {
                            list.toggle_pin(id);
                        }
                        self.save_inactive_session(ws_id);
                    }
                    self.sync_workspaces();
                    let filter = library.get_bookmarks_filter();
                    self.populate_bookmarks(filter.as_str());
                }
                return;
            }
        }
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
