//! Workspaces: named collections of pinned bookmarks/folders and active selection,
//! persisted as `<profile>/workspaces/<id>.tmt` and ordered by most-recent use in `session.db`.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use tomet_ast::{
    Attribute, Block, Data, Document, Element, EntryKey, Inline, Member, Name, Placement,
    PlainValue, Section, Text, Tuple, Value,
};

use crate::input::{is_pinnable_url, without_fragment};
use crate::notes::generate_note_id;
use crate::profile::Profile;
use crate::session::{self, DEFAULT_WORKSPACE_ID};
use crate::storage;

const WORKSPACE_KIND: &str = "nitium.workspace";
const WORKSPACE_VERSION: &str = "0.1.0";

/// Flattened representation of a workspace's pinned tree for sidebar rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinnedTreeEntry {
    Folder {
        path: String,
        name: String,
        depth: usize,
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
        let base = {
            let t = name.trim();
            if t.is_empty() { "Folder" } else { t }
        };
        let unique = unique_folder_name(&self.items, base);
        self.items.push(WorkspaceNode::Folder {
            name: unique.clone(),
            icon: None,
            color: None,
            children: Vec::new(),
        });
        unique
    }

    /// Renames the folder at `path` to `new_name`.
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
            WorkspaceNode::Folder { name, children, .. } => {
                let path = match parent_path {
                    Some(p) => format!("{p}/{name}"),
                    None => name.clone(),
                };
                out.push(PinnedTreeEntry::Folder {
                    path: path.clone(),
                    name: name.clone(),
                    depth,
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

/// Ordered list of workspaces with a guaranteed non-empty active selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspaces {
    items: Vec<Workspace>,
    active_id: String,
}

impl Default for Workspaces {
    fn default() -> Self {
        Self {
            items: vec![Workspace {
                id: DEFAULT_WORKSPACE_ID.to_string(),
                name: "Default".to_string(),
                icon: None,
                color: None,
                items: Vec::new(),
            }],
            active_id: DEFAULT_WORKSPACE_ID.to_string(),
        }
    }
}

impl Workspaces {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads workspaces from `<profile>/workspaces/*.tmt`, ordered by most-recently-used
    /// timestamp from `session.db` (ties broken by case-insensitive display name, then ID).
    /// Corrupt `.tmt` files are moved aside to `.corrupt`.
    /// Falls back to `Self::default()` if the directory is missing or contains no valid workspaces.
    pub fn load(profile: &Profile) -> Self {
        let dir = profile.workspaces_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                eprintln!("nitium-core: cannot read {}: {err}", dir.display());
                return Self::default();
            }
        };

        let mut loaded = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("tmt") || !path.is_file() {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|stem| !stem.is_empty())
            else {
                continue;
            };
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(err) => {
                    eprintln!("nitium-core: cannot read {}: {err}", path.display());
                    continue;
                }
            };
            match parse_workspace_tmt(id, &text) {
                Ok(ws) => loaded.push(ws),
                Err(err) => {
                    let aside = storage::move_aside_corrupt(&path);
                    eprintln!(
                        "nitium-core: {} is corrupt ({err}); moving it to {}",
                        path.display(),
                        aside.display()
                    );
                }
            }
        }

        if loaded.is_empty() {
            return Self::default();
        }

        let last_used = session::load_workspace_last_used(profile);
        let any_used = loaded
            .iter()
            .any(|w| last_used.get(&w.id).copied().unwrap_or(0) > 0);
        loaded.sort_by(|a, b| {
            let ta = last_used.get(&a.id).copied().unwrap_or(0);
            let tb = last_used.get(&b.id).copied().unwrap_or(0);
            tb.cmp(&ta)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });

        let active_id = if any_used {
            loaded[0].id.clone()
        } else if loaded.iter().any(|w| w.id == DEFAULT_WORKSPACE_ID) {
            DEFAULT_WORKSPACE_ID.to_string()
        } else {
            loaded[0].id.clone()
        };

        Self {
            items: loaded,
            active_id,
        }
    }

    /// Saves a single workspace `id` as `<profile>/workspaces/<id>.tmt`.
    pub fn save_workspace(&self, profile: &Profile, id: &str) -> io::Result<()> {
        let Some(ws) = self.get(id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("workspace `{id}` not found"),
            ));
        };
        let text = encode_workspace_tmt(ws);
        storage::save_text(&profile.workspace_path(id), &text)
    }

    /// Removes `<profile>/workspaces/<id>.tmt`, treating `NotFound` as `Ok(())`.
    pub fn delete_workspace_file(profile: &Profile, id: &str) -> io::Result<()> {
        match fs::remove_file(profile.workspace_path(id)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }

    pub fn list(&self) -> &[Workspace] {
        &self.items
    }

    pub fn active(&self) -> &Workspace {
        self.get(&self.active_id).unwrap_or(&self.items[0])
    }

    pub fn active_id(&self) -> &str {
        &self.active_id
    }

    pub fn active_index(&self) -> usize {
        self.items
            .iter()
            .position(|w| w.id == self.active_id)
            .unwrap_or(0)
    }

    pub fn get(&self, id: &str) -> Option<&Workspace> {
        self.items.iter().find(|w| w.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Workspace> {
        self.items.iter_mut().find(|w| w.id == id)
    }

    /// Creates a new workspace with `name` (or `"Workspace N"` when blank),
    /// assigns an immutable timestamp ID (`YYYYMMDD-HHMMSS-<4hex>`), inserts it
    /// at the front (most recently used), and returns it.
    pub fn create(&mut self, name: &str) -> &Workspace {
        let trimmed = name.trim();
        let display_name = if trimmed.is_empty() {
            self.next_default_name()
        } else {
            trimmed.to_string()
        };
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let id = generate_note_id(now_unix, |candidate| self.has_id(candidate));
        self.items.insert(
            0,
            Workspace {
                id,
                name: display_name,
                icon: None,
                color: None,
                items: Vec::new(),
            },
        );
        &self.items[0]
    }

    /// Renames workspace `id` to the trimmed `name` if non-empty.
    pub fn rename(&mut self, id: &str, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(ws) = self.items.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        ws.name = trimmed.to_string();
        true
    }

    /// Removes workspace `id` if more than one workspace exists.
    /// Switches the active workspace to an adjacent one when removing the active workspace,
    /// returning `Some(active_id)` after removal.
    pub fn remove(&mut self, id: &str) -> Option<String> {
        if self.items.len() <= 1 {
            return None;
        }
        let index = self.items.iter().position(|w| w.id == id)?;
        self.items.remove(index);
        if self.active_id == id {
            let next_index = index.min(self.items.len() - 1);
            self.active_id = self.items[next_index].id.clone();
        }
        Some(self.active_id.clone())
    }

    /// Selects workspace `id` as active if it exists and promotes it to the front (MRU).
    pub fn select(&mut self, id: &str) -> bool {
        let Some(index) = self.items.iter().position(|w| w.id == id) else {
            return false;
        };
        if index != 0 {
            let item = self.items.remove(index);
            self.items.insert(0, item);
        }
        self.active_id = id.to_string();
        true
    }

    /// Returns the workspace ID at `(active + delta) mod len` when multiple workspaces exist.
    pub fn relative_id(&self, delta: isize) -> Option<&str> {
        if self.items.len() <= 1 {
            return None;
        }
        let count = self.items.len() as isize;
        let active = self.active_index() as isize;
        let next = (active + delta).rem_euclid(count) as usize;
        self.items.get(next).map(|w| w.id.as_str())
    }

    fn next_default_name(&self) -> String {
        let mut n = 1usize;
        loop {
            let candidate = format!("Workspace {n}");
            if !self.items.iter().any(|w| w.name == candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    fn has_id(&self, id: &str) -> bool {
        self.items.iter().any(|w| w.id == id)
    }
}

fn text_val(s: &str) -> Value {
    Value::from(cotomet::Scalar::Text(s.to_string()))
}

/// Encodes a [`Workspace`] as a Tomet (`.tmt`) document via `tomet-ast` and `tomet-printer`,
/// representing folders as native Tomet sections (`= Folder`, `== Subfolder`).
pub fn encode_workspace_tmt(ws: &Workspace) -> String {
    let kind_args = Tuple::try_from_parts(
        [text_val(WORKSPACE_KIND)],
        [(
            EntryKey::Name("version".to_string()),
            Member::Value(text_val(WORKSPACE_VERSION)),
        )],
    )
    .expect("static kind args are unique");
    let kind_decl = Attribute {
        name: Name::bare("kind"),
        args: Some(kind_args),
        content: None,
        id: None,
        span: Default::default(),
    };

    let mut meta_pairs = vec![("name".to_string(), text_val(&ws.name))];
    if let Some(icon) = normalized_optional(ws.icon.as_deref()) {
        meta_pairs.push(("icon".to_string(), text_val(icon)));
    }
    if let Some(color) = normalized_optional(ws.color.as_deref()) {
        meta_pairs.push(("color".to_string(), text_val(color)));
    }
    let meta_decl = Attribute {
        name: Name::bare("meta"),
        args: Some(Tuple::from_named(meta_pairs)),
        content: None,
        id: None,
        span: Default::default(),
    };

    let body = build_blocks(&ws.items, 1);
    let doc = Document::new(vec![kind_decl, meta_decl], body, Default::default());
    tomet_printer::document_to_tmt(&doc)
}

fn build_blocks(nodes: &[WorkspaceNode], section_level: usize) -> Vec<Block> {
    // Emit bookmarks before sections at every level so root/folder bookmarks are never
    // accidentally absorbed into a preceding section when re-parsed.
    let mut blocks = Vec::new();
    for node in nodes {
        if let WorkspaceNode::Bookmark {
            url,
            title,
            note,
            icon,
            color,
        } = node
        {
            blocks.push(build_bookmark_block(
                url,
                title.as_deref(),
                note.as_deref(),
                icon.as_deref(),
                color.as_deref(),
            ));
        }
    }
    for node in nodes {
        if let WorkspaceNode::Folder {
            name,
            icon,
            color,
            children,
        } = node
        {
            let mut sec_pairs = Vec::new();
            if let Some(icon) = normalized_optional(icon.as_deref()) {
                sec_pairs.push(("icon".to_string(), text_val(icon)));
            }
            if let Some(color) = normalized_optional(color.as_deref()) {
                sec_pairs.push(("color".to_string(), text_val(color)));
            }
            let mut sec = Section::new(
                section_level,
                vec![Inline::Text(Text::new(name.as_str(), Default::default()))],
                Default::default(),
            );
            if !sec_pairs.is_empty() {
                sec.data.args = Some(Tuple::from_named(sec_pairs));
            }
            sec.blocks = build_blocks(children, section_level + 1);
            blocks.push(Block::Section(sec));
        }
    }
    blocks
}

fn build_bookmark_block(
    url: &str,
    title: Option<&str>,
    note: Option<&str>,
    icon: Option<&str>,
    color: Option<&str>,
) -> Block {
    let mut bindings = Vec::new();
    if let Some(title) = normalized_optional(title) {
        bindings.push((
            EntryKey::Name("title".to_string()),
            Member::Value(text_val(title)),
        ));
    }
    if let Some(note) = normalized_optional(note) {
        bindings.push((
            EntryKey::Name("note".to_string()),
            Member::Value(text_val(note)),
        ));
    }
    if let Some(icon) = normalized_optional(icon) {
        bindings.push((
            EntryKey::Name("icon".to_string()),
            Member::Value(text_val(icon)),
        ));
    }
    if let Some(color) = normalized_optional(color) {
        bindings.push((
            EntryKey::Name("color".to_string()),
            Member::Value(text_val(color)),
        ));
    }
    let args = Tuple::try_from_parts([text_val(url)], bindings)
        .expect("static bookmark keys are unique");
    Block::Element(Element {
        name: Name::bare("bookmark"),
        placement: Placement::Block,
        data: Data {
            args: Some(args),
            ..Default::default()
        },
        content: None,
        id: None,
        connects: Vec::new(),
        span: Default::default(),
    })
}

fn normalized_optional(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Parses a Tomet (`.tmt`) document into a [`Workspace`] with the given `id`.
pub fn parse_workspace_tmt(id: &str, text: &str) -> tomet_ast_parser::Result<Workspace> {
    let doc: Document = tomet_ast_parser::parse_document(text)?;

    let mut name: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut color: Option<String> = None;

    for attr in &doc.header {
        if !attr.name.is_bare_named("meta") {
            continue;
        }
        let Some(args) = &attr.args else {
            continue;
        };
        if let Some(parsed_name) = args.get("name").and_then(value_as_trimmed_string) {
            name = Some(parsed_name);
        }
        if let Some(val) = args.get("icon") {
            icon = value_as_trimmed_string(val);
        }
        if let Some(val) = args.get("color") {
            color = value_as_trimmed_string(val);
        }
    }

    let items = parse_blocks(&doc.body);

    Ok(Workspace {
        id: id.to_string(),
        name: name.unwrap_or_else(|| id.to_string()),
        icon,
        color,
        items,
    })
}

fn parse_blocks(blocks: &[Block]) -> Vec<WorkspaceNode> {
    let mut nodes = Vec::new();
    for block in blocks {
        match block {
            Block::Element(el) => {
                if let Some(node) = parse_element(el) {
                    nodes.push(node);
                }
            }
            Block::Section(sec) => {
                let raw_title = section_title_text(&sec.title);
                let name = if raw_title.is_empty() {
                    "Folder".to_string()
                } else {
                    raw_title
                };
                let (icon, color) = parse_icon_color(sec.data.args.as_ref());
                let children = parse_blocks(&sec.blocks);
                nodes.push(WorkspaceNode::Folder {
                    name,
                    icon,
                    color,
                    children,
                });
            }
            Block::Paragraph(p) => {
                for inline in &p.content {
                    if let Inline::Element(el) = inline
                        && let Some(node) = parse_element(el)
                    {
                        nodes.push(node);
                    }
                }
            }
            _ => {}
        }
    }
    nodes
}

fn section_title_text(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for inline in inlines {
        match inline {
            Inline::Text(t) => out.push_str(&t.value),
            Inline::SoftBreak(_) => out.push(' '),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn parse_element(el: &Element) -> Option<WorkspaceNode> {
    let args = el.data.args.as_ref();
    if el.name.is_bare_named("bookmark") {
        let raw_url = args.and_then(|t| positional_string(t, 0))?;
        let url = without_fragment(&raw_url);
        if !is_pinnable_url(url) {
            return None;
        }
        let title = args
            .and_then(|t| t.get("title"))
            .and_then(value_as_trimmed_string);
        let note = args
            .and_then(|t| t.get("note"))
            .and_then(value_as_trimmed_string);
        let (icon, color) = parse_icon_color(args);
        Some(WorkspaceNode::Bookmark {
            url: url.to_string(),
            title,
            note,
            icon,
            color,
        })
    } else {
        None
    }
}

fn parse_icon_color(args: Option<&Tuple>) -> (Option<String>, Option<String>) {
    let Some(args) = args else {
        return (None, None);
    };
    let icon = args.get("icon").and_then(value_as_trimmed_string);
    let color = args.get("color").and_then(value_as_trimmed_string);
    (icon, color)
}

fn positional_string(args: &Tuple, index: usize) -> Option<String> {
    args.nth_unnamed(index)
        .or_else(|| args.get(&index.to_string()))
        .and_then(value_as_trimmed_string)
}

fn value_as_trimmed_string(val: &Value) -> Option<String> {
    let PlainValue::Text(s) = val.to_plain().ok()? else {
        return None;
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    #[test]
    fn default_has_single_default_workspace() {
        let ws = Workspaces::default();
        assert_eq!(ws.list().len(), 1);
        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(ws.active_index(), 0);
        assert_eq!(ws.active().name, "Default");
        assert_eq!(ws.get(DEFAULT_WORKSPACE_ID), Some(ws.active()));
        assert_eq!(ws.relative_id(1), None);
        assert_eq!(ws.relative_id(-1), None);
    }

    #[test]
    fn create_generates_timestamp_id_and_handles_blank_and_collisions() {
        let mut ws = Workspaces::new();

        let work_id = ws.create("  My Work!  ").id.clone();
        assert_eq!(ws.get(&work_id).unwrap().name, "My Work!");
        assert!(crate::notes::is_valid_note_id(&work_id));

        // Duplicate name gets a distinct immutable ID.
        let work_dup_id = ws.create("My Work!").id.clone();
        assert_ne!(work_dup_id, work_id);
        assert!(crate::notes::is_valid_note_id(&work_dup_id));

        // Empty/whitespace name generates "Workspace N".
        let auto1_id = ws.create("   ").id.clone();
        assert_eq!(ws.get(&auto1_id).unwrap().name, "Workspace 1");

        // Non-ASCII name works with an immutable ASCII ID.
        let non_ascii_id = ws.create("仕事").id.clone();
        assert_eq!(ws.get(&non_ascii_id).unwrap().name, "仕事");
        assert!(crate::notes::is_valid_note_id(&non_ascii_id));

        // Next blank name picks next unused Workspace N.
        let auto2_id = ws.create("").id.clone();
        assert_eq!(ws.get(&auto2_id).unwrap().name, "Workspace 2");

        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
    }

    #[test]
    fn rename_requires_non_empty_name_and_existing_id() {
        let mut ws = Workspaces::new();
        let id = ws.create("Research").id.clone();

        assert!(!ws.rename(&id, "   "));
        assert!(!ws.rename("missing", "New Name"));
        assert!(ws.rename(&id, "  Deep Research  "));
        assert_eq!(ws.get(&id).unwrap().name, "Deep Research");
    }

    #[test]
    fn select_promotes_to_front_and_relative_navigation_wraps_around() {
        let mut ws = Workspaces::new();
        let b = ws.create("Beta").id.clone();
        let c = ws.create("Gamma").id.clone();
        // Items are [c, b, default] because create inserts at front.

        assert!(!ws.select("unknown"));
        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(ws.relative_id(1), Some(c.as_str()));
        assert_eq!(ws.relative_id(-1), Some(b.as_str()));

        // Selecting promotes `c` to index 0.
        assert!(ws.select(&c));
        assert_eq!(ws.active_index(), 0);
        assert_eq!(ws.relative_id(1), Some(b.as_str()));
        assert_eq!(ws.relative_id(-1), Some(DEFAULT_WORKSPACE_ID));
    }

    #[test]
    fn remove_keeps_at_least_one_and_switches_adjacent_when_active() {
        let mut ws = Workspaces::new();
        assert_eq!(ws.remove(DEFAULT_WORKSPACE_ID), None);

        let b = ws.create("B").id.clone();
        let c = ws.create("C").id.clone();
        assert_eq!(ws.remove("nonexistent"), None);

        // Removing inactive workspace keeps current active.
        assert!(ws.select(&b));
        assert_eq!(ws.remove(&c), Some(b.clone()));
        assert_eq!(ws.active_id(), b);

        // Removing active falls back to remaining workspace.
        assert_eq!(ws.remove(&b), Some(DEFAULT_WORKSPACE_ID.to_string()));
        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(ws.list().len(), 1);

        // Cannot remove the last remaining workspace.
        assert_eq!(ws.remove(DEFAULT_WORKSPACE_ID), None);

        // Removing active picks the remaining workspace.
        let next = ws.create("Next").id.clone();
        assert_eq!(ws.remove(DEFAULT_WORKSPACE_ID), Some(next.clone()));
        assert_eq!(ws.active_id(), next);
    }

    #[test]
    fn tmt_round_trip_with_nested_folders_and_no_braces() {
        let original = Workspace {
            id: "dev".to_string(),
            name: "Dev & Docs".to_string(),
            icon: Some("code".to_string()),
            color: Some("#3b82f6".to_string()),
            items: vec![
                WorkspaceNode::Bookmark {
                    url: "https://doc.rust-lang.org/std/".to_string(),
                    title: Some("Rust Std".to_string()),
                    note: Some("Core docs".to_string()),
                    icon: Some("book".to_string()),
                    color: Some("#dea584".to_string()),
                },
                WorkspaceNode::Folder {
                    name: "Empty".to_string(),
                    icon: None,
                    color: None,
                    children: vec![],
                },
                WorkspaceNode::Folder {
                    name: "Projects".to_string(),
                    icon: Some("folder".to_string()),
                    color: Some("#22c55e".to_string()),
                    children: vec![
                        WorkspaceNode::Bookmark {
                            url: "https://github.com".to_string(),
                            title: None,
                            note: None,
                            icon: None,
                            color: None,
                        },
                        WorkspaceNode::Folder {
                            name: "Deep".to_string(),
                            icon: Some("layers".to_string()),
                            color: None,
                            children: vec![WorkspaceNode::Bookmark {
                                url: "https://servo.org".to_string(),
                                title: None,
                                note: None,
                                icon: Some("globe".to_string()),
                                color: Some("#ef4444".to_string()),
                            }],
                        },
                    ],
                },
            ],
        };

        let encoded = encode_workspace_tmt(&original);
        assert!(!encoded.contains("@folder"), "unexpected `@folder` in:\n{encoded}");
        assert!(encoded.contains("=[Projects]"), "missing section in:\n{encoded}");
        assert!(encoded.contains("==[Deep]"), "missing subsection in:\n{encoded}");

        let decoded = parse_workspace_tmt("dev", &encoded).expect("parse round-trip");
        assert_eq!(decoded, original);
    }

    #[test]
    fn parses_hand_edited_consecutive_and_blank_separated_elements() {
        let src = r##"::kind(nitium.workspace, version: "0.1.0")
::meta(name: "Hand Edited", icon: star, color: "#f59e0b")

@bookmark("https://one.example/#sec", icon: link)
@bookmark("https://two.example/")

@bookmark("https://three.example/")

= [Work](icon: briefcase)

@bookmark("https://four.example/")
@bookmark("about:blank")
"##;

        let ws = parse_workspace_tmt("hand", src).expect("parse hand-edited");
        assert_eq!(ws.id, "hand");
        assert_eq!(ws.name, "Hand Edited");
        assert_eq!(ws.icon.as_deref(), Some("star"));
        assert_eq!(ws.color.as_deref(), Some("#f59e0b"));
        assert_eq!(
            ws.items,
            vec![
                WorkspaceNode::Bookmark {
                    url: "https://one.example/".to_string(),
                    title: None,
                    note: None,
                    icon: Some("link".to_string()),
                    color: None,
                },
                WorkspaceNode::Bookmark {
                    url: "https://two.example/".to_string(),
                    title: None,
                    note: None,
                    icon: None,
                    color: None,
                },
                WorkspaceNode::Bookmark {
                    url: "https://three.example/".to_string(),
                    title: None,
                    note: None,
                    icon: None,
                    color: None,
                },
                WorkspaceNode::Folder {
                    name: "Work".to_string(),
                    icon: Some("briefcase".to_string()),
                    color: None,
                    children: vec![WorkspaceNode::Bookmark {
                        url: "https://four.example/".to_string(),
                        title: None,
                        note: None,
                        icon: None,
                        color: None,
                    }],
                },
            ]
        );
    }

    #[test]
    fn load_sorts_by_mru_then_name_moves_corrupt_aside_and_saves_deletes() {
        let profile = Profile::from_dir(scratch_dir("workspaces-io"));

        let mut ws = Workspaces::new();
        let dev_id = ws.create("Dev").id.clone();
        let alpha_id = ws.create("Alpha").id.clone();
        ws.get_mut(&dev_id)
            .unwrap()
            .add_pinned("https://rust-lang.org/#top");

        ws.save_workspace(&profile, DEFAULT_WORKSPACE_ID)
            .expect("save default");
        ws.save_workspace(&profile, &dev_id).expect("save dev");
        ws.save_workspace(&profile, &alpha_id).expect("save alpha");

        // Record MRU order: alpha -> dev (most recent).
        session::touch_workspace_used(&profile, &alpha_id).expect("touch alpha");
        session::touch_workspace_used(&profile, &dev_id).expect("touch dev");

        // Write a corrupt `.tmt` file (unclosed `[` content).
        let corrupt_path = profile.workspace_path("broken");
        fs::write(&corrupt_path, "@folder(\"Broken\")[\n").expect("write corrupt");
        // Write a non-`.tmt` file that should be ignored.
        fs::write(profile.workspaces_dir().join("notes.txt"), "ignored").expect("write notes");

        let loaded = Workspaces::load(&profile);
        let ids: Vec<&str> = loaded.list().iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec![dev_id.as_str(), alpha_id.as_str(), DEFAULT_WORKSPACE_ID]);
        assert_eq!(loaded.active_id(), dev_id);
        assert_eq!(
            loaded.get(&dev_id).unwrap().pinned_urls(),
            vec!["https://rust-lang.org/"]
        );

        assert!(!corrupt_path.exists());
        assert!(profile.workspaces_dir().join("broken.tmt.corrupt").exists());

        Workspaces::delete_workspace_file(&profile, &alpha_id).expect("delete alpha");
        assert!(!profile.workspace_path(&alpha_id).exists());
        // Deleting again succeeds (NotFound -> Ok).
        Workspaces::delete_workspace_file(&profile, &alpha_id).expect("delete missing");
    }

    #[test]
    fn load_missing_dir_returns_default_and_untouched_sorts_by_name() {
        let missing_profile = Profile::from_dir(scratch_dir("workspaces-missing").join("nope"));
        assert_eq!(Workspaces::load(&missing_profile), Workspaces::default());

        let profile = Profile::from_dir(scratch_dir("workspaces-no-default"));
        let mut ws = Workspaces::new();
        let beta = ws.create("Beta").id.clone();
        let alpha = ws.create("Alpha").id.clone();
        ws.remove(DEFAULT_WORKSPACE_ID);
        ws.save_workspace(&profile, &beta).expect("save beta");
        ws.save_workspace(&profile, &alpha).expect("save alpha");

        let loaded = Workspaces::load(&profile);
        let ids: Vec<&str> = loaded.list().iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec![alpha.as_str(), beta.as_str()]);
        assert_eq!(loaded.active_id(), alpha);

        let fallback_name = parse_workspace_tmt("custom", "::meta(name: \"  \")\n").unwrap();
        assert_eq!(fallback_name.name, "custom");
        let no_meta = parse_workspace_tmt("bare", "").unwrap();
        assert_eq!(no_meta.name, "bare");
    }

    #[test]
    fn pinned_urls_add_and_remove_work_recursively_with_dedup_and_fragments() {
        let mut ws = Workspace {
            id: "dev".to_string(),
            name: "Dev".to_string(),
            icon: None,
            color: None,
            items: vec![WorkspaceNode::Folder {
                name: "Docs".to_string(),
                icon: None,
                color: None,
                children: vec![
                    WorkspaceNode::Bookmark {
                        url: "https://example.com/a#one".to_string(),
                        title: None,
                        note: None,
                        icon: None,
                        color: None,
                    },
                    WorkspaceNode::Bookmark {
                        url: "https://example.com/a#two".to_string(),
                        title: None,
                        note: None,
                        icon: None,
                        color: None,
                    },
                ],
            }],
        };

        assert_eq!(ws.pinned_urls(), vec!["https://example.com/a"]);
        assert!(!ws.add_pinned("about:blank"));
        assert!(!ws.add_pinned("https://example.com/a#other"));
        assert!(ws.add_pinned("https://example.com/b#frag"));
        assert_eq!(
            ws.pinned_urls(),
            vec!["https://example.com/a", "https://example.com/b"]
        );

        assert!(!ws.remove_pinned("https://example.com/missing"));
        assert!(ws.remove_pinned("https://example.com/a#different"));
        assert_eq!(ws.pinned_urls(), vec!["https://example.com/b"]);
    }
}
