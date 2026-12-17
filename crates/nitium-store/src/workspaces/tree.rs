//! Workspace pinned-tab tree model and recursive folder/bookmark operations.

use std::collections::HashSet;

use nitium_core::input::{is_pinnable_url, without_fragment};

pub enum PinnedTreeEntry {
    Folder {
        path: String,
        name: String,
        depth: usize,
        /// Whether the folder is expanded in the sidebar.
        open: bool,
    },
    Bookmark {
        url: String,
        folder_path: Option<String>,
        depth: usize,
    },
}

/// An entry in a workspace's pinned tree: either a bookmark or a folder of child nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceNode {
    Bookmark {
        url: String,
        title: Option<String>,
        note: Option<String>,
        icon: Option<String>,
        color: Option<String>,
    },
    Folder {
        name: String,
        icon: Option<String>,
        color: Option<String>,
        /// Whether the folder is expanded in the sidebar (persisted as `open: true`; folders
        /// start closed).
        open: bool,
        children: Vec<WorkspaceNode>,
    },
}

/// Metadata and pinned bookmark tree for a single browser workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub items: Vec<WorkspaceNode>,
}

impl Workspace {
    /// Depth-first list of all pinned bookmark URLs (fragment stripped, deduplicated preserving order).
    pub fn pinned_urls(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        collect_pinned_urls(&self.items, &mut out, &mut seen);
        out
    }

    /// Appends `url` (with `#fragment` stripped) as a top-level `WorkspaceNode::Bookmark`
    /// if it is a web URL and not already present anywhere in `pinned_urls()`.
    pub fn add_pinned(&mut self, url: &str) -> bool {
        self.add_pinned_with_meta(url, None, None)
    }

    /// Appends `url` (with `#fragment` stripped) along with optional workspace-scoped
    /// `title` and `note`.
    pub fn add_pinned_with_meta(
        &mut self,
        url: &str,
        title: Option<String>,
        note: Option<String>,
    ) -> bool {
        let url = without_fragment(url);
        if !is_pinnable_url(url) {
            return false;
        }
        if self.pinned_urls().iter().any(|existing| existing == url) {
            return false;
        }
        let title = title
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let note = note
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.items.push(WorkspaceNode::Bookmark {
            url: url.to_string(),
            title,
            note,
            icon: None,
            color: None,
        });
        true
    }

    /// Returns `(title, note)` stored for a pinned `url` (ignoring `#fragment`).
    pub fn pinned_meta(&self, url: &str) -> Option<(Option<&str>, Option<&str>)> {
        find_pinned_meta(&self.items, without_fragment(url))
    }

    /// Updates `(title, note)` on the pinned node matching `url` (ignoring `#fragment`).
    pub fn set_pinned_meta(
        &mut self,
        url: &str,
        title: Option<String>,
        note: Option<String>,
    ) -> bool {
        let title = title
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let note = note
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        update_pinned_meta(&mut self.items, without_fragment(url), &title, &note)
    }

    /// Returns a flattened depth-first list of folders and pinned bookmarks for sidebar display.
    pub fn pinned_tree_entries(&self) -> Vec<PinnedTreeEntry> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        collect_tree_entries(&self.items, None, 0, &mut out, &mut seen);
        out
    }

    /// Returns all folder paths (slash-separated, e.g. `"Papers"`, `"Papers/Proofs"`).
    pub fn folder_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        collect_folder_paths(&self.items, None, &mut out);
        out
    }

    /// Creates a new top-level folder (Tomet section), ensuring a unique sibling name,
    /// and returns its path.
    pub fn create_folder(&mut self, name: &str) -> String {
        self.create_folder_in(None, name)
            .expect("root folder creation always succeeds")
    }

    /// Creates a new folder under `parent_path` (`None` = workspace root), supporting
    /// arbitrary nesting depth (`=`, `==`, `===`, ...). Returns the new folder's full path.
    pub fn create_folder_in(&mut self, parent_path: Option<&str>, name: &str) -> Option<String> {
        let base = {
            let t = name.trim();
            if t.is_empty() { "Folder" } else { t }
        };
        let parent_clean = parent_path.map(str::trim).filter(|s| !s.is_empty());
        let target_vec = match parent_clean {
            None => &mut self.items,
            Some(path) => {
                let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
                find_folder_children_mut(&mut self.items, &segments)?
            }
        };
        let unique = unique_folder_name(target_vec, base);
        target_vec.push(WorkspaceNode::Folder {
            name: unique.clone(),
            icon: None,
            color: None,
            open: false,
            children: Vec::new(),
        });
        Some(match parent_clean {
            None => unique,
            Some(p) => format!("{p}/{unique}"),
        })
    }

    /// Moves the folder at `src_path` (including all nested subfolders and bookmarks) into
    /// `dest_parent_path` (`None` = workspace root). Prevents cycles (dropping into self or
    /// any descendant) and deduplicates sibling folder names if needed. Returns the new path.
    pub fn move_folder(
        &mut self,
        src_path: &str,
        dest_parent_path: Option<&str>,
    ) -> Option<String> {
        let src_segments: Vec<String> = src_path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if src_segments.is_empty() {
            return None;
        }
        let src_norm = src_segments.join("/");
        let dest_clean = dest_parent_path
            .map(|p| {
                p.split('/')
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .filter(|s| !s.is_empty());

        // Reject no-op moves into the same parent or cycles into self / descendants.
        let current_parent = if src_segments.len() > 1 {
            Some(src_segments[..src_segments.len() - 1].join("/"))
        } else {
            None
        };
        if current_parent == dest_clean {
            return None;
        }
        if let Some(ref dest) = dest_clean {
            if dest == &src_norm || dest.starts_with(&format!("{src_norm}/")) {
                return None;
            }
            // Verify destination exists before removing source.
            let dest_segs: Vec<&str> = dest.split('/').collect();
            find_folder_children_mut(&mut self.items, &dest_segs)?;
        }

        let src_refs: Vec<&str> = src_segments.iter().map(String::as_str).collect();
        let mut moved = take_folder_node(&mut self.items, &src_refs)?;

        let dest_vec = match dest_clean.as_deref() {
            None => &mut self.items,
            Some(dest) => {
                let dest_segs: Vec<&str> = dest.split('/').collect();
                find_folder_children_mut(&mut self.items, &dest_segs)?
            }
        };

        let new_name = if let WorkspaceNode::Folder { ref mut name, .. } = moved {
            let unique = unique_folder_name(dest_vec, name);
            *name = unique.clone();
            unique
        } else {
            return None;
        };
        dest_vec.push(moved);

        Some(match dest_clean {
            None => new_name,
            Some(dest) => format!("{dest}/{new_name}"),
        })
    }

    /// Renames the folder at `path` to `new_name`.
    /// Expands or collapses the folder at `path`. Returns whether anything changed.
    pub fn set_folder_open(&mut self, path: &str, open: bool) -> bool {
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let Some((last, parents)) = segments.split_last() else {
            return false;
        };
        let siblings = if parents.is_empty() {
            &mut self.items
        } else {
            let Some(children) = find_folder_children_mut(&mut self.items, parents) else {
                return false;
            };
            children
        };
        for node in siblings.iter_mut() {
            if let WorkspaceNode::Folder {
                name, open: state, ..
            } = node
                && name == last
            {
                let changed = *state != open;
                *state = open;
                return changed;
            }
        }
        false
    }

    /// Whether the folder at `path` is expanded (`None` when there is no such folder).
    pub fn is_folder_open(&self, path: &str) -> Option<bool> {
        self.pinned_tree_entries().into_iter().find_map(|entry| match entry {
            PinnedTreeEntry::Folder { path: p, open, .. } if p == path => Some(open),
            _ => None,
        })
    }

    pub fn rename_folder(&mut self, path: &str, new_name: &str) -> bool {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return false;
        }
        rename_folder_by_segments(&mut self.items, &segments, trimmed)
    }

    /// Deletes the folder at `path`, preserving any pinned bookmarks inside by moving them
    /// to the workspace root so no pinned tabs are lost.
    pub fn delete_folder(&mut self, path: &str) -> bool {
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return false;
        }
        let mut rescued = Vec::new();
        let deleted = delete_folder_by_segments(&mut self.items, &segments, &mut rescued);
        if deleted {
            // Keep root bookmarks before top-level folders so sections remain clean.
            let insert_at = self
                .items
                .iter()
                .position(|n| matches!(n, WorkspaceNode::Folder { .. }))
                .unwrap_or(self.items.len());
            for (i, bm) in rescued.into_iter().enumerate() {
                self.items.insert(insert_at + i, bm);
            }
        }
        deleted
    }

    /// Moves a pinned bookmark (`url`) into `folder_path` (`None` = workspace root).
    pub fn move_pinned_to_folder(&mut self, url: &str, folder_path: Option<&str>) -> bool {
        let target = without_fragment(url);
        let Some(node) = take_pinned_node(&mut self.items, target) else {
            return false;
        };
        match folder_path.map(str::trim).filter(|s| !s.is_empty()) {
            None => {
                let insert_at = self
                    .items
                    .iter()
                    .position(|n| matches!(n, WorkspaceNode::Folder { .. }))
                    .unwrap_or(self.items.len());
                self.items.insert(insert_at, node);
                true
            }
            Some(path) => {
                let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
                if insert_into_folder(&mut self.items, &segments, node.clone()) {
                    true
                } else {
                    self.items.push(node);
                    false
                }
            }
        }
    }

    /// Reorders pinned bookmark `url` to the position of `target_url` (moving into
    /// `target_url`'s folder if they differed).
    pub fn reorder_pinned(&mut self, url: &str, target_url: &str) -> bool {
        let src = without_fragment(url);
        let dst = without_fragment(target_url);
        if src == dst {
            return false;
        }
        let Some(node) = take_pinned_node(&mut self.items, src) else {
            return false;
        };
        if insert_before_bookmark(&mut self.items, dst, node.clone()) {
            true
        } else {
            self.items.push(node);
            false
        }
    }

    /// Recursively removes any `Bookmark` matching `url` (ignoring `#fragment`).
    /// Returns `true` if at least one bookmark was removed.
    pub fn remove_pinned(&mut self, url: &str) -> bool {
        remove_pinned_from(&mut self.items, without_fragment(url))
    }
}

fn collect_pinned_urls(nodes: &[WorkspaceNode], out: &mut Vec<String>, seen: &mut HashSet<String>) {
    for node in nodes {
        match node {
            WorkspaceNode::Bookmark { url, .. } => {
                let normalized = without_fragment(url);
                if seen.insert(normalized.to_string()) {
                    out.push(normalized.to_string());
                }
            }
            WorkspaceNode::Folder { children, .. } => {
                collect_pinned_urls(children, out, seen);
            }
        }
    }
}

fn remove_pinned_from(nodes: &mut Vec<WorkspaceNode>, target: &str) -> bool {
    let mut removed = false;
    let mut idx = 0;
    while idx < nodes.len() {
        match &mut nodes[idx] {
            WorkspaceNode::Bookmark { url, .. } => {
                if without_fragment(url) == target {
                    nodes.remove(idx);
                    removed = true;
                    continue;
                }
            }
            WorkspaceNode::Folder { children, .. } => {
                if remove_pinned_from(children, target) {
                    removed = true;
                }
            }
        }
        idx += 1;
    }
    removed
}

fn find_pinned_meta<'a>(
    nodes: &'a [WorkspaceNode],
    target: &str,
) -> Option<(Option<&'a str>, Option<&'a str>)> {
    for node in nodes {
        match node {
            WorkspaceNode::Bookmark {
                url, title, note, ..
            } => {
                if without_fragment(url) == target {
                    return Some((title.as_deref(), note.as_deref()));
                }
            }
            WorkspaceNode::Folder { children, .. } => {
                if let Some(found) = find_pinned_meta(children, target) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn update_pinned_meta(
    nodes: &mut [WorkspaceNode],
    target: &str,
    new_title: &Option<String>,
    new_note: &Option<String>,
) -> bool {
    let mut updated = false;
    for node in nodes {
        match node {
            WorkspaceNode::Bookmark {
                url, title, note, ..
            } => {
                if without_fragment(url) == target {
                    *title = new_title.clone();
                    *note = new_note.clone();
                    updated = true;
                }
            }
            WorkspaceNode::Folder { children, .. } => {
                if update_pinned_meta(children, target, new_title, new_note) {
                    updated = true;
                }
            }
        }
    }
    updated
}

fn collect_tree_entries(
    nodes: &[WorkspaceNode],
    parent_path: Option<&str>,
    depth: usize,
    out: &mut Vec<PinnedTreeEntry>,
    seen: &mut HashSet<String>,
) {
    for node in nodes {
        match node {
            WorkspaceNode::Bookmark { url, .. } => {
                let clean = without_fragment(url);
                if is_pinnable_url(clean) && seen.insert(clean.to_string()) {
                    out.push(PinnedTreeEntry::Bookmark {
                        url: clean.to_string(),
                        folder_path: parent_path.map(str::to_string),
                        depth,
                    });
                }
            }
            WorkspaceNode::Folder {
                name,
                open,
                children,
                ..
            } => {
                let path = match parent_path {
                    Some(p) => format!("{p}/{name}"),
                    None => name.clone(),
                };
                out.push(PinnedTreeEntry::Folder {
                    path: path.clone(),
                    name: name.clone(),
                    depth,
                    open: *open,
                });
                collect_tree_entries(children, Some(&path), depth + 1, out, seen);
            }
        }
    }
}

fn collect_folder_paths(
    nodes: &[WorkspaceNode],
    parent_path: Option<&str>,
    out: &mut Vec<String>,
) {
    for node in nodes {
        if let WorkspaceNode::Folder { name, children, .. } = node {
            let path = match parent_path {
                Some(p) => format!("{p}/{name}"),
                None => name.clone(),
            };
            out.push(path.clone());
            collect_folder_paths(children, Some(&path), out);
        }
    }
}

fn unique_folder_name(siblings: &[WorkspaceNode], base: &str) -> String {
    let exists = |cand: &str| {
        siblings
            .iter()
            .any(|n| matches!(n, WorkspaceNode::Folder { name, .. } if name == cand))
    };
    if !exists(base) {
        return base.to_string();
    }
    let mut n = 2usize;
    loop {
        let cand = format!("{base} {n}");
        if !exists(&cand) {
            return cand;
        }
        n += 1;
    }
}

fn rename_folder_by_segments(
    nodes: &mut [WorkspaceNode],
    segments: &[&str],
    new_name: &str,
) -> bool {
    let Some((&first, rest)) = segments.split_first() else {
        return false;
    };
    for node in nodes {
        if let WorkspaceNode::Folder { name, children, .. } = node
            && name == first
        {
            if rest.is_empty() {
                *name = new_name.to_string();
                return true;
            }
            return rename_folder_by_segments(children, rest, new_name);
        }
    }
    false
}


fn collect_all_bookmarks(nodes: Vec<WorkspaceNode>, out: &mut Vec<WorkspaceNode>) {
    for node in nodes {
        match node {
            bm @ WorkspaceNode::Bookmark { .. } => out.push(bm),
            WorkspaceNode::Folder { children, .. } => collect_all_bookmarks(children, out),
        }
    }
}

fn delete_folder_by_segments(
    nodes: &mut Vec<WorkspaceNode>,
    segments: &[&str],
    rescued: &mut Vec<WorkspaceNode>,
) -> bool {
    let Some((&first, rest)) = segments.split_first() else {
        return false;
    };
    for idx in 0..nodes.len() {
        let matches_name = matches!(&nodes[idx], WorkspaceNode::Folder { name, .. } if name == first);
        if matches_name {
            if rest.is_empty() {
                if let WorkspaceNode::Folder { children, .. } = nodes.remove(idx) {
                    collect_all_bookmarks(children, rescued);
                }
                return true;
            }
            if let WorkspaceNode::Folder { children, .. } = &mut nodes[idx] {
                return delete_folder_by_segments(children, rest, rescued);
            }
        }
    }
    false
}


fn take_pinned_node(nodes: &mut Vec<WorkspaceNode>, target: &str) -> Option<WorkspaceNode> {
    for idx in 0..nodes.len() {
        match &mut nodes[idx] {
            WorkspaceNode::Bookmark { url, .. } if without_fragment(url) == target => {
                return Some(nodes.remove(idx));
            }
            WorkspaceNode::Folder { children, .. } => {
                if let Some(found) = take_pinned_node(children, target) {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}

fn insert_into_folder(
    nodes: &mut [WorkspaceNode],
    segments: &[&str],
    item: WorkspaceNode,
) -> bool {
    let Some((&first, rest)) = segments.split_first() else {
        return false;
    };
    for node in nodes {
        if let WorkspaceNode::Folder { name, children, .. } = node
            && name == first
        {
            if rest.is_empty() {
                let insert_at = children
                    .iter()
                    .position(|n| matches!(n, WorkspaceNode::Folder { .. }))
                    .unwrap_or(children.len());
                children.insert(insert_at, item);
                return true;
            }
            return insert_into_folder(children, rest, item);
        }
    }
    false
}


fn insert_before_bookmark(
    nodes: &mut Vec<WorkspaceNode>,
    target_url: &str,
    item: WorkspaceNode,
) -> bool {
    for idx in 0..nodes.len() {
        match &mut nodes[idx] {
            WorkspaceNode::Bookmark { url, .. } if without_fragment(url) == target_url => {
                nodes.insert(idx, item);
                return true;
            }
            WorkspaceNode::Folder { children, .. } => {
                if insert_before_bookmark(children, target_url, item.clone()) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn find_folder_children_mut<'a>(
    nodes: &'a mut Vec<WorkspaceNode>,
    segments: &[&str],
) -> Option<&'a mut Vec<WorkspaceNode>> {
    let (&first, rest) = segments.split_first()?;
    for node in nodes {
        if let WorkspaceNode::Folder { name, children, .. } = node
            && name == first
        {
            if rest.is_empty() {
                return Some(children);
            }
            return find_folder_children_mut(children, rest);
        }
    }
    None
}

fn take_folder_node(nodes: &mut Vec<WorkspaceNode>, segments: &[&str]) -> Option<WorkspaceNode> {
    let (&first, rest) = segments.split_first()?;
    for idx in 0..nodes.len() {
        let matches = matches!(&nodes[idx], WorkspaceNode::Folder { name, .. } if name == first);
        if matches {
            if rest.is_empty() {
                return Some(nodes.remove(idx));
            }
            if let WorkspaceNode::Folder { children, .. } = &mut nodes[idx] {
                return take_folder_node(children, rest);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspaces::codec::{encode_workspace_tmt, parse_workspace_tmt};

    #[test]
    fn multi_level_folders_nest_move_guard_cycles_and_round_trip() {
        let mut ws = Workspace {
            id: "test".into(),
            name: "Research".into(),
            icon: None,
            color: None,
            items: Vec::new(),
        };

        let p1 = ws.create_folder("Papers");
        let p2 = ws.create_folder_in(Some(&p1), "2026").unwrap();
        let p3 = ws.create_folder_in(Some(&p2), "Drafts").unwrap();
        assert_eq!(p3, "Papers/2026/Drafts");

        assert!(ws.add_pinned("https://arxiv.org/abs/1234.5678"));
        assert!(ws.move_pinned_to_folder("https://arxiv.org/abs/1234.5678", Some(&p3)));

        // Cycle prevention: cannot move a folder into itself or a descendant.
        assert!(ws.move_folder("Papers", Some("Papers")).is_none());
        assert!(ws.move_folder("Papers", Some("Papers/2026")).is_none());
        assert!(ws.move_folder("Papers", Some("Papers/2026/Drafts")).is_none());

        // Move deep folder to root, then nest into another folder.
        let moved_root = ws.move_folder("Papers/2026/Drafts", None).unwrap();
        assert_eq!(moved_root, "Drafts");
        let renested = ws.move_folder("Drafts", Some("Papers/2026")).unwrap();
        assert_eq!(renested, "Papers/2026/Drafts");

        // Verify Tomet encoding produces =[], ==[], ===[] sections and round-trips cleanly.
        let tmt = encode_workspace_tmt(&ws);
        assert!(tmt.contains("=[Papers]"), "missing level-1 section:\n{tmt}");
        assert!(tmt.contains("==[2026]"), "missing level-2 section:\n{tmt}");
        assert!(tmt.contains("===[Drafts]"), "missing level-3 section:\n{tmt}");

        let reparsed = parse_workspace_tmt("test", &tmt).unwrap();
        assert_eq!(reparsed.folder_paths(), vec!["Papers", "Papers/2026", "Papers/2026/Drafts"]);
        assert_eq!(reparsed.pinned_urls(), vec!["https://arxiv.org/abs/1234.5678"]);
    }
}


