//! Adaptive bookmark bar: renders an existing Nitium tree (`bookmarks.tmt` root/collection,
//! a specific workspace's pinned tree, or the current workspace's pinned tree) as a horizontal
//! or vertical bar without introducing a separate storage file.

use nitium_store::bookmarks_tree::BookmarkTreeNode;
use nitium_store::settings::SettingsExt;
use nitium_store::workspaces::WorkspaceNode;
use slint::{ModelRc, SharedString, VecModel};

use crate::{BookmarkBarItem, BookmarkBarSourceOption, MenuRow};

use super::BrowserApp;
use super::controls::Popup;

fn short_url_label(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| url.to_string())
}

fn find_collection_children<'a>(
    nodes: &'a [BookmarkTreeNode],
    path: &str,
) -> Option<&'a [BookmarkTreeNode]> {
    let mut current = nodes;
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        let next = current.iter().find_map(|node| match node {
            BookmarkTreeNode::Collection { name, children } if name == segment => {
                Some(children.as_slice())
            }
            _ => None,
        })?;
        current = next;
    }
    Some(current)
}

fn find_workspace_folder_children<'a>(
    nodes: &'a [WorkspaceNode],
    path: &str,
) -> Option<&'a [WorkspaceNode]> {
    let mut current = nodes;
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        let next = current.iter().find_map(|node| match node {
            WorkspaceNode::Folder { name, children, .. } if name == segment => {
                Some(children.as_slice())
            }
            _ => None,
        })?;
        current = next;
    }
    Some(current)
}

impl BrowserApp {
    fn resolve_bookmark_label(&self, url: &str, preferred_title: Option<&str>) -> String {
        if let Some(t) = preferred_title.map(str::trim).filter(|s| !s.is_empty()) {
            return t.to_string();
        }
        if let Some(bm) = self.bookmarks.borrow().get(url) {
            let t = bm.title.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
        short_url_label(url)
    }

    fn build_bookmark_bar_source_options(&self) -> Vec<BookmarkBarSourceOption> {
        let mut out = vec![
            BookmarkBarSourceOption {
                id: "bookmarks".into(),
                label: "Bookmarks (Root)".into(),
            },
            BookmarkBarSourceOption {
                id: "workspace:current".into(),
                label: "Current workspace".into(),
            },
        ];

        for col in self.bookmark_tree.borrow().collection_entries() {
            out.push(BookmarkBarSourceOption {
                id: format!("collection:{}", col.path).into(),
                label: format!("Collection: {}", col.path).into(),
            });
        }

        for ws in self.workspaces.borrow().list() {
            out.push(BookmarkBarSourceOption {
                id: format!("workspace:{}", ws.id).into(),
                label: format!("Workspace: {}", ws.name).into(),
            });
        }

        out
    }

    fn bookmark_nodes_to_bar_items(
        &self,
        nodes: &[BookmarkTreeNode],
        prefix: &str,
    ) -> Vec<BookmarkBarItem> {
        let mut items = Vec::with_capacity(nodes.len());
        for node in nodes {
            match node {
                BookmarkTreeNode::Collection { name, .. } => {
                    let path = if prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{prefix}/{name}")
                    };
                    items.push(BookmarkBarItem {
                        is_folder: true,
                        folder_path: path.into(),
                        label: name.as_str().into(),
                        url: SharedString::new(),
                        has_favicon: false,
                        favicon: slint::Image::default(),
                    });
                }
                BookmarkTreeNode::Item { url } => {
                    let label = self.resolve_bookmark_label(url, None);
                    let favicon = self.resolve_favicon(url);
                    let has_favicon = favicon.is_some();
                    items.push(BookmarkBarItem {
                        is_folder: false,
                        folder_path: SharedString::new(),
                        label: label.into(),
                        url: url.as_str().into(),
                        has_favicon,
                        favicon: favicon.unwrap_or_default(),
                    });
                }
            }
        }
        items
    }

    fn workspace_nodes_to_bar_items(
        &self,
        nodes: &[WorkspaceNode],
        prefix: &str,
    ) -> Vec<BookmarkBarItem> {
        let mut items = Vec::with_capacity(nodes.len());
        for node in nodes {
            match node {
                WorkspaceNode::Folder { name, .. } => {
                    let path = if prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{prefix}/{name}")
                    };
                    items.push(BookmarkBarItem {
                        is_folder: true,
                        folder_path: path.into(),
                        label: name.as_str().into(),
                        url: SharedString::new(),
                        has_favicon: false,
                        favicon: slint::Image::default(),
                    });
                }
                WorkspaceNode::Bookmark {
                    url,
                    title,
                    ..
                } => {
                    let label = self.resolve_bookmark_label(url, title.as_deref());
                    let favicon = self.resolve_favicon(url);
                    let has_favicon = favicon.is_some();
                    items.push(BookmarkBarItem {
                        is_folder: false,
                        folder_path: SharedString::new(),
                        label: label.into(),
                        url: url.as_str().into(),
                        has_favicon,
                        favicon: favicon.unwrap_or_default(),
                    });
                }
            }
        }
        items
    }

    /// Rebuilds the bookmark bar items and source selector options for this window.
    pub(super) fn sync_bookmark_bar_local(&self) {
        let (visible, source) = {
            let s = self.settings.borrow();
            (s.bookmark_bar_visible, s.bookmark_bar_source.clone())
        };

        let (source_label, items) = if let Some(col_path) = source.strip_prefix("collection:") {
            let tree = self.bookmark_tree.borrow();
            if let Some(children) = find_collection_children(&tree.items, col_path) {
                let name = col_path.rsplit('/').next().unwrap_or(col_path).to_string();
                (name, self.bookmark_nodes_to_bar_items(children, col_path))
            } else {
                (
                    "Bookmarks".to_string(),
                    self.bookmark_nodes_to_bar_items(&tree.items, ""),
                )
            }
        } else if source == "workspace:current" {
            let ws_id = self.active_workspace_id();
            let workspaces = self.workspaces.borrow();
            if let Some(ws) = workspaces.get(&ws_id) {
                (
                    ws.name.clone(),
                    self.workspace_nodes_to_bar_items(&ws.items, ""),
                )
            } else {
                ("Workspace".to_string(), Vec::new())
            }
        } else if let Some(ws_id) = source.strip_prefix("workspace:") {
            let workspaces = self.workspaces.borrow();
            if let Some(ws) = workspaces.get(ws_id) {
                (
                    ws.name.clone(),
                    self.workspace_nodes_to_bar_items(&ws.items, ""),
                )
            } else {
                let tree = self.bookmark_tree.borrow();
                (
                    "Bookmarks".to_string(),
                    self.bookmark_nodes_to_bar_items(&tree.items, ""),
                )
            }
        } else {
            let tree = self.bookmark_tree.borrow();
            (
                "Bookmarks".to_string(),
                self.bookmark_nodes_to_bar_items(&tree.items, ""),
            )
        };

        if let Some(browser) = self.browser() {
            browser.set_bookmark_bar_visible(visible);
            browser.set_bookmark_bar_source_label(source_label.into());
            browser.set_bookmark_bar_items(ModelRc::new(VecModel::from(items)));
        }

        if let Some(settings_ui) = self.settings_ui() {
            settings_ui.set_settings_bookmark_bar_visible(visible);
            settings_ui.set_settings_bookmark_bar_source(source.into());
            settings_ui.set_bookmark_bar_sources(ModelRc::new(VecModel::from(
                self.build_bookmark_bar_source_options(),
            )));
        }
    }

    pub(super) fn sync_bookmark_bar_all(&self) {
        self.sync_bookmark_bar_local();
        self.for_each_peer(BrowserApp::sync_bookmark_bar_local);
    }

    pub(super) fn toggle_bookmark_bar(&self) {
        let next = !self.settings.borrow().bookmark_bar_visible;
        self.set_bookmark_bar_visible(next);
    }

    pub(super) fn set_bookmark_bar_visible(&self, visible: bool) {
        {
            let mut s = self.settings.borrow_mut();
            if s.bookmark_bar_visible == visible {
                return;
            }
            s.bookmark_bar_visible = visible;
            if let Some(profile) = self.profile.as_ref()
                && let Err(err) = s.save(profile)
            {
                eprintln!("nitium: cannot save settings: {err}");
            }
        }
        self.sync_bookmark_bar_all();
    }

    pub(super) fn set_bookmark_bar_source(&self, source: &str) {
        let next = source.trim();
        let next = if next.is_empty() { "bookmarks" } else { next };
        {
            let mut s = self.settings.borrow_mut();
            if s.bookmark_bar_source == next {
                return;
            }
            s.bookmark_bar_source = next.to_string();
            if let Some(profile) = self.profile.as_ref()
                && let Err(err) = s.save(profile)
            {
                eprintln!("nitium: cannot save settings: {err}");
            }
        }
        self.sync_bookmark_bar_all();
    }

    pub(super) fn open_bookmark_bar_item(&self, url: &str, new_tab: bool) {
        if url.is_empty() {
            return;
        }
        if new_tab {
            self.open_tab(url, true);
        } else {
            self.navigate(url);
        }
    }

    /// Opens a bookmark bar folder's contents as a dropdown/popout via the unified `MenuLayer`.
    pub(super) fn open_bookmark_bar_folder(&self, folder_path: &str, x: f32, y: f32) {
        let source = self.settings.borrow().bookmark_bar_source.clone();
        let mut rows = Vec::new();
        let mut urls: Vec<Option<String>> = Vec::new();

        if source == "workspace:current" || source.starts_with("workspace:") {
            let ws_id = if source == "workspace:current" {
                self.active_workspace_id()
            } else {
                source
                    .strip_prefix("workspace:")
                    .unwrap_or("")
                    .to_string()
            };
            let workspaces = self.workspaces.borrow();
            if let Some(ws) = workspaces.get(&ws_id)
                && let Some(children) = find_workspace_folder_children(&ws.items, folder_path)
            {
                self.collect_workspace_folder_rows(children, false, &mut rows, &mut urls);
            }
        } else {
            let tree = self.bookmark_tree.borrow();
            if let Some(children) = find_collection_children(&tree.items, folder_path) {
                self.collect_bookmark_folder_rows(children, false, &mut rows, &mut urls);
            }
        }

        if rows.is_empty() {
            rows.push(MenuRow {
                label: "(Empty folder)".into(),
                icon: SharedString::new(),
                enabled: false,
                separator: false,
                checked: false,
                heading: true,
                indented: false,
            });
            urls.push(None);
        }

        self.show_popup(
            rows,
            x,
            y,
            220.0,
            true,
            Popup::BookmarkBarFolder { urls },
        );
    }

    fn collect_bookmark_folder_rows(
        &self,
        nodes: &[BookmarkTreeNode],
        indented: bool,
        rows: &mut Vec<MenuRow>,
        urls: &mut Vec<Option<String>>,
    ) {
        for node in nodes {
            match node {
                BookmarkTreeNode::Item { url } => {
                    let label = self.resolve_bookmark_label(url, None);
                    rows.push(MenuRow {
                        label: label.into(),
                        icon: "bookmark".into(),
                        enabled: true,
                        separator: false,
                        checked: false,
                        heading: false,
                        indented,
                    });
                    urls.push(Some(url.clone()));
                }
                BookmarkTreeNode::Collection { name, children } => {
                    rows.push(MenuRow {
                        label: name.as_str().into(),
                        icon: SharedString::new(),
                        enabled: false,
                        separator: false,
                        checked: false,
                        heading: true,
                        indented,
                    });
                    urls.push(None);
                    self.collect_bookmark_folder_rows(children, true, rows, urls);
                }
            }
        }
    }

    fn collect_workspace_folder_rows(
        &self,
        nodes: &[WorkspaceNode],
        indented: bool,
        rows: &mut Vec<MenuRow>,
        urls: &mut Vec<Option<String>>,
    ) {
        for node in nodes {
            match node {
                WorkspaceNode::Bookmark { url, title, .. } => {
                    let label = self.resolve_bookmark_label(url, title.as_deref());
                    rows.push(MenuRow {
                        label: label.into(),
                        icon: "link".into(),
                        enabled: true,
                        separator: false,
                        checked: false,
                        heading: false,
                        indented,
                    });
                    urls.push(Some(url.clone()));
                }
                WorkspaceNode::Folder { name, children, .. } => {
                    rows.push(MenuRow {
                        label: name.as_str().into(),
                        icon: SharedString::new(),
                        enabled: false,
                        separator: false,
                        checked: false,
                        heading: true,
                        indented,
                    });
                    urls.push(None);
                    self.collect_workspace_folder_rows(children, true, rows, urls);
                }
            }
        }
    }

    /// Opens a quick source-picker menu for the bookmark bar at window coordinates `(x, y)`.
    pub(super) fn open_bookmark_bar_source_menu(&self, x: f32, y: f32) {
        let current = self.settings.borrow().bookmark_bar_source.clone();
        let options = self.build_bookmark_bar_source_options();
        let mut rows = Vec::with_capacity(options.len());
        let mut source_ids = Vec::with_capacity(options.len());

        for opt in options {
            let id = opt.id.to_string();
            rows.push(MenuRow {
                label: opt.label,
                icon: SharedString::new(),
                enabled: true,
                separator: false,
                checked: id == current,
                heading: false,
                indented: false,
            });
            source_ids.push(id);
        }

        self.show_popup(
            rows,
            x,
            y,
            220.0,
            true,
            Popup::BookmarkBarSource { source_ids },
        );
    }
}
