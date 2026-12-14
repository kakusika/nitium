//! Workspaces: named collections of pinned bookmarks/folders and active selection,
//! persisted as `<profile>/workspaces/<id>.tmt` with ordering in `<profile>/workspaces.ctmt`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;

use tomet_ast::{Block, Document, Element, Inline, PlainValue, Tuple, Value};

use crate::input::{is_pinnable_url, without_fragment};
use crate::profile::Profile;
use crate::session::DEFAULT_WORKSPACE_ID;
use crate::storage;

const FILE_HEADER: &str = "::kind(nitium.workspace, version: \"0.1.0\")";
const INDEX_HEADER: &str = "::kind(nitium.workspaces, version: \"0.1.0\")";

/// An entry in a workspace's pinned tree: either a bookmark or a folder of child nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceNode {
    Bookmark {
        url: String,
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
        let url = without_fragment(url);
        if !is_pinnable_url(url) {
            return false;
        }
        if self.pinned_urls().iter().any(|existing| existing == url) {
            return false;
        }
        self.items.push(WorkspaceNode::Bookmark {
            url: url.to_string(),
            icon: None,
            color: None,
        });
        true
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

    /// Loads workspaces from `<profile>/workspaces/*.tmt`, ordered according to
    /// `<profile>/workspaces.ctmt` (with unlisted workspaces appended alphabetically by `id`).
    /// Corrupt `.tmt` or `workspaces.ctmt` files are moved aside to `.corrupt`.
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

        let order = load_workspace_order(profile);
        let rank: HashMap<&str, usize> = order
            .iter()
            .enumerate()
            .map(|(idx, id)| (id.as_str(), idx))
            .collect();
        loaded.sort_by(|a, b| {
            let ra = rank.get(a.id.as_str()).copied().unwrap_or(usize::MAX);
            let rb = rank.get(b.id.as_str()).copied().unwrap_or(usize::MAX);
            ra.cmp(&rb).then_with(|| a.id.cmp(&b.id))
        });

        let active_id = if loaded.iter().any(|w| w.id == DEFAULT_WORKSPACE_ID) {
            DEFAULT_WORKSPACE_ID.to_string()
        } else {
            loaded[0].id.clone()
        };

        Self {
            items: loaded,
            active_id,
        }
    }

    /// Saves the workspace ordering to `<profile>/workspaces.ctmt`, preserving
    /// user comments and formatting when an existing valid `.ctmt` file is present.
    pub fn save_order(&self, profile: &Profile) -> io::Result<()> {
        let ids = self
            .items
            .iter()
            .map(|ws| cotomet::Value::Scalar(cotomet::Scalar::Text(ws.id.clone())));
        let scope = cotomet::Scope::from_entries([(
            "order".to_string(),
            cotomet::Member::Value(cotomet::Value::Tuple(cotomet::Tuple::from_unnamed(ids))),
        )]);

        let path = profile.workspaces_path();
        let rendered = if let Ok(existing) = fs::read_to_string(&path)
            && let Ok(mut doc) = cotomet::edit::Document::parse(&existing)
            && doc.apply_scope(&scope).is_ok()
        {
            let mut text = doc.as_str().to_string();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text
        } else {
            format!("{INDEX_HEADER}\n\n{}\n", cotomet::print_scope(&scope))
        };

        storage::save_text(&path, &rendered)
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
    /// assigns a unique slug ID, appends it to the list, and returns it.
    pub fn create(&mut self, name: &str) -> &Workspace {
        let trimmed = name.trim();
        let display_name = if trimmed.is_empty() {
            self.next_default_name()
        } else {
            trimmed.to_string()
        };
        let id = self.unique_slug(&display_name);
        self.items.push(Workspace {
            id,
            name: display_name,
            icon: None,
            color: None,
            items: Vec::new(),
        });
        self.items
            .last()
            .expect("items is non-empty immediately after push")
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

    /// Selects workspace `id` as active if it exists.
    pub fn select(&mut self, id: &str) -> bool {
        if self.items.iter().any(|w| w.id == id) {
            self.active_id = id.to_string();
            true
        } else {
            false
        }
    }

    /// Moves workspace `id` by `delta` positions (clamped to list bounds).
    /// Returns `true` if the workspace order changed.
    pub fn move_by(&mut self, id: &str, delta: isize) -> bool {
        let Some(index) = self.items.iter().position(|w| w.id == id) else {
            return false;
        };
        let target = (index as isize + delta).clamp(0, (self.items.len() - 1) as isize) as usize;
        if target == index {
            return false;
        }
        let item = self.items.remove(index);
        self.items.insert(target, item);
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

    fn unique_slug(&self, name: &str) -> String {
        let base = slugify(name);
        if !base.is_empty() && !self.has_id(&base) {
            return base;
        }
        let prefix = if base.is_empty() { "workspace" } else { &base };
        let mut suffix = if base.is_empty() { 1usize } else { 2usize };
        loop {
            let candidate = format!("{prefix}-{suffix}");
            if !self.has_id(&candidate) {
                return candidate;
            }
            suffix += 1;
        }
    }

    fn has_id(&self, id: &str) -> bool {
        self.items.iter().any(|w| w.id == id)
    }
}

fn load_workspace_order(profile: &Profile) -> Vec<String> {
    let path = profile.workspaces_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            eprintln!("nitium-core: cannot read {}: {err}", path.display());
            return Vec::new();
        }
    };

    let doc = match cotomet::parse_document(&text) {
        Ok(doc) => doc,
        Err(err) => {
            let aside = storage::move_aside_corrupt(&path);
            eprintln!(
                "nitium-core: {} is corrupt ({err}); moving it to {}",
                path.display(),
                aside.display()
            );
            return Vec::new();
        }
    };

    let Some(tuple) = doc.body.get_value("order").and_then(cotomet::Value::as_tuple) else {
        return Vec::new();
    };

    let mut order = Vec::new();
    let mut seen = HashSet::new();
    for raw in tuple.unnamed().filter_map(cotomet::Value::as_str) {
        let id = raw.trim();
        if !id.is_empty() && seen.insert(id.to_string()) {
            order.push(id.to_string());
        }
    }
    order
}

/// Encodes a [`Workspace`] as a Tomet (`.tmt`) document without `{}` blocks.
pub fn encode_workspace_tmt(ws: &Workspace) -> String {
    let mut out = String::new();
    out.push_str(FILE_HEADER);
    out.push('\n');

    out.push_str("::meta(name: ");
    tomet_spelling::write_scalar_string(&ws.name, &mut out);
    if let Some(icon) = normalized_optional(ws.icon.as_deref()) {
        out.push_str(", icon: ");
        tomet_spelling::write_scalar_string(icon, &mut out);
    }
    if let Some(color) = normalized_optional(ws.color.as_deref()) {
        out.push_str(", color: ");
        tomet_spelling::write_scalar_string(color, &mut out);
    }
    out.push_str(")\n");

    if !ws.items.is_empty() {
        out.push('\n');
        for node in &ws.items {
            write_node(node, 0, &mut out);
        }
    }

    out
}

fn write_node(node: &WorkspaceNode, depth: usize, out: &mut String) {
    push_indent(depth, out);
    match node {
        WorkspaceNode::Bookmark { url, icon, color } => {
            out.push_str("@bookmark(");
            tomet_spelling::write_scalar_string(url, out);
            write_optional_attrs(icon.as_deref(), color.as_deref(), out);
            out.push_str(")\n");
        }
        WorkspaceNode::Folder {
            name,
            icon,
            color,
            children,
        } => {
            out.push_str("@folder(");
            tomet_spelling::write_scalar_string(name, out);
            write_optional_attrs(icon.as_deref(), color.as_deref(), out);
            if children.is_empty() {
                out.push_str(")[]\n");
            } else {
                out.push_str(")[\n");
                for child in children {
                    write_node(child, depth + 1, out);
                }
                push_indent(depth, out);
                out.push_str("]\n");
            }
        }
    }
}

fn write_optional_attrs(icon: Option<&str>, color: Option<&str>, out: &mut String) {
    if let Some(icon) = normalized_optional(icon) {
        out.push_str(", icon: ");
        tomet_spelling::write_scalar_string(icon, out);
    }
    if let Some(color) = normalized_optional(color) {
        out.push_str(", color: ");
        tomet_spelling::write_scalar_string(color, out);
    }
}

fn push_indent(depth: usize, out: &mut String) {
    for _ in 0..depth {
        out.push_str("  ");
    }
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

fn parse_element(el: &Element) -> Option<WorkspaceNode> {
    let args = el.data.args.as_ref();
    if el.name.is_bare_named("bookmark") {
        let raw_url = args.and_then(|t| positional_string(t, 0))?;
        let url = without_fragment(&raw_url);
        if !is_pinnable_url(url) {
            return None;
        }
        let (icon, color) = parse_icon_color(args);
        Some(WorkspaceNode::Bookmark {
            url: url.to_string(),
            icon,
            color,
        })
    } else if el.name.is_bare_named("folder") {
        let name = args
            .and_then(|t| positional_string(t, 0))
            .unwrap_or_else(|| "Folder".to_string());
        let (icon, color) = parse_icon_color(args);
        let children = el
            .content
            .as_deref()
            .map(parse_blocks)
            .unwrap_or_default();
        Some(WorkspaceNode::Folder {
            name,
            icon,
            color,
            children,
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

fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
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
    fn create_generates_slug_and_handles_blank_and_collisions() {
        let mut ws = Workspaces::new();

        let work = ws.create("  My Work!  ");
        assert_eq!(work.name, "My Work!");
        assert_eq!(work.id, "my-work");

        // Duplicate name gets numeric suffix.
        let work_dup = ws.create("My Work!");
        assert_eq!(work_dup.id, "my-work-2");

        // Collision with Default gets suffix.
        let default_dup = ws.create("Default");
        assert_eq!(default_dup.id, "default-2");

        // Empty/whitespace name generates "Workspace N".
        let auto1 = ws.create("   ");
        assert_eq!(auto1.name, "Workspace 1");
        assert_eq!(auto1.id, "workspace-1");

        // Non-ASCII / punctuation-only name falls back to workspace-N id.
        let non_ascii = ws.create("仕事");
        assert_eq!(non_ascii.name, "仕事");
        assert_eq!(non_ascii.id, "workspace-2");

        // Next blank name picks next unused Workspace N.
        let auto2 = ws.create("");
        assert_eq!(auto2.name, "Workspace 2");
        assert_eq!(auto2.id, "workspace-2-2");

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
    fn select_and_relative_navigation_wrap_around() {
        let mut ws = Workspaces::new();
        let b = ws.create("Beta").id.clone();
        let c = ws.create("Gamma").id.clone();

        assert!(!ws.select("unknown"));
        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(ws.relative_id(-1), Some(c.as_str()));
        assert_eq!(ws.relative_id(1), Some(b.as_str()));

        assert!(ws.select(&c));
        assert_eq!(ws.active_index(), 2);
        assert_eq!(ws.relative_id(1), Some(DEFAULT_WORKSPACE_ID));
        assert_eq!(ws.relative_id(-1), Some(b.as_str()));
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

        // Removing active at end falls back to left neighbour.
        assert_eq!(ws.remove(&b), Some(DEFAULT_WORKSPACE_ID.to_string()));
        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(ws.list().len(), 1);

        // Cannot remove the last remaining workspace.
        assert_eq!(ws.remove(DEFAULT_WORKSPACE_ID), None);

        // Removing active at index 0 picks right neighbour.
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
                            icon: None,
                            color: None,
                        },
                        WorkspaceNode::Folder {
                            name: "Deep".to_string(),
                            icon: Some("layers".to_string()),
                            color: None,
                            children: vec![WorkspaceNode::Bookmark {
                                url: "https://servo.org".to_string(),
                                icon: Some("globe".to_string()),
                                color: Some("#ef4444".to_string()),
                            }],
                        },
                    ],
                },
            ],
        };

        let encoded = encode_workspace_tmt(&original);
        assert!(!encoded.contains('{'), "unexpected `{{` in:\n{encoded}");
        assert!(!encoded.contains('}'), "unexpected `}}` in:\n{encoded}");
        assert!(!encoded.contains("order"), "unexpected `order` in:\n{encoded}");
        assert!(encoded.contains("@folder(Empty)[]"), "missing empty folder syntax in:\n{encoded}");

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

@folder("Work", icon: briefcase)[
  @bookmark("https://four.example/")
  @bookmark("about:blank")
  @folder("")[]
]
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
                    icon: Some("link".to_string()),
                    color: None,
                },
                WorkspaceNode::Bookmark {
                    url: "https://two.example/".to_string(),
                    icon: None,
                    color: None,
                },
                WorkspaceNode::Bookmark {
                    url: "https://three.example/".to_string(),
                    icon: None,
                    color: None,
                },
                WorkspaceNode::Folder {
                    name: "Work".to_string(),
                    icon: Some("briefcase".to_string()),
                    color: None,
                    children: vec![
                        WorkspaceNode::Bookmark {
                            url: "https://four.example/".to_string(),
                            icon: None,
                            color: None,
                        },
                        WorkspaceNode::Folder {
                            name: "Folder".to_string(),
                            icon: None,
                            color: None,
                            children: vec![],
                        },
                    ],
                },
            ]
        );
    }

    #[test]
    fn load_sorts_by_workspaces_ctmt_and_alphabetically_moves_corrupt_aside_and_saves_deletes() {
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
        ws.save_order(&profile).expect("save order");

        // Write a corrupt `.tmt` file (unclosed `[` content).
        let corrupt_path = profile.workspace_path("broken");
        fs::write(&corrupt_path, "@folder(\"Broken\")[\n").expect("write corrupt");
        // Write a non-`.tmt` file that should be ignored.
        fs::write(profile.workspaces_dir().join("notes.txt"), "ignored").expect("write notes");

        let loaded = Workspaces::load(&profile);
        let ids: Vec<&str> = loaded.list().iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec![DEFAULT_WORKSPACE_ID, "dev", "alpha"]);
        assert_eq!(loaded.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(
            loaded.get("dev").unwrap().pinned_urls(),
            vec!["https://rust-lang.org/"]
        );

        assert!(!corrupt_path.exists());
        assert!(profile.workspaces_dir().join("broken.tmt.corrupt").exists());

        Workspaces::delete_workspace_file(&profile, "alpha").expect("delete alpha");
        assert!(!profile.workspace_path("alpha").exists());
        // Deleting again succeeds (NotFound -> Ok).
        Workspaces::delete_workspace_file(&profile, "alpha").expect("delete missing");
    }

    #[test]
    fn load_missing_dir_returns_default_and_non_default_active_picks_first() {
        let missing_profile = Profile::from_dir(scratch_dir("workspaces-missing").join("nope"));
        assert_eq!(Workspaces::load(&missing_profile), Workspaces::default());

        let profile = Profile::from_dir(scratch_dir("workspaces-no-default"));
        let mut ws = Workspaces::new();
        let beta = ws.create("Beta").id.clone();
        let alpha = ws.create("Alpha").id.clone();
        ws.remove(DEFAULT_WORKSPACE_ID);
        ws.save_workspace(&profile, &beta).expect("save beta");
        ws.save_workspace(&profile, &alpha).expect("save alpha");
        ws.save_order(&profile).expect("save order");

        let loaded = Workspaces::load(&profile);
        let ids: Vec<&str> = loaded.list().iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec!["beta", "alpha"]);
        assert_eq!(loaded.active_id(), "beta");

        let fallback_name = parse_workspace_tmt("custom", "::meta(name: \"  \")\n").unwrap();
        assert_eq!(fallback_name.name, "custom");
        let no_meta = parse_workspace_tmt("bare", "").unwrap();
        assert_eq!(no_meta.name, "bare");
    }

    #[test]
    fn workspaces_ctmt_order_round_trip_unlisted_unknown_comments_and_corrupt() {
        let profile = Profile::from_dir(scratch_dir("workspaces-ctmt-order"));

        let mut ws = Workspaces::new();
        let dev = ws.create("Dev").id.clone();
        let research = ws.create("Research").id.clone();
        ws.save_workspace(&profile, DEFAULT_WORKSPACE_ID)
            .expect("save default");
        ws.save_workspace(&profile, &dev).expect("save dev");
        ws.save_workspace(&profile, &research)
            .expect("save research");
        ws.save_order(&profile).expect("save order");

        let saved_ctmt = fs::read_to_string(profile.workspaces_path()).expect("read workspaces.ctmt");
        assert!(saved_ctmt.starts_with(INDEX_HEADER));
        assert!(saved_ctmt.contains("order: (default, dev, research)"));

        // Round-trip preserves order.
        let loaded = Workspaces::load(&profile);
        let ids: Vec<&str> = loaded.list().iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec!["default", "dev", "research"]);

        // Add unlisted `.tmt` files and hand-edit `workspaces.ctmt` with unknown IDs,
        // duplicates, blanks, and a user comment.
        let mut extra = Workspaces::new();
        let zebra = extra.create("Zebra").id.clone();
        let alpha = extra.create("Alpha").id.clone();
        extra.save_workspace(&profile, &zebra).expect("save zebra");
        extra.save_workspace(&profile, &alpha).expect("save alpha");

        let hand_edited = format!(
            "{INDEX_HEADER}\n\n// Keep my custom workspace ordering\norder: (research, ghost, \"  \", research, default)\n"
        );
        fs::write(profile.workspaces_path(), hand_edited).expect("write hand-edited");

        let loaded_hand = Workspaces::load(&profile);
        let ids_hand: Vec<&str> = loaded_hand.list().iter().map(|w| w.id.as_str()).collect();
        // Listed IDs first in sequence (`ghost` ignored), unlisted `.tmt` follow alphabetically.
        assert_eq!(ids_hand, vec!["research", "default", "alpha", "dev", "zebra"]);

        // Saving order preserves the user comment in `workspaces.ctmt`.
        loaded_hand.save_order(&profile).expect("resave order");
        let after_save = fs::read_to_string(profile.workspaces_path()).expect("read after save");
        assert!(after_save.contains("// Keep my custom workspace ordering"));
        assert!(after_save.contains("order: (research, default, alpha, dev, zebra)"));
        assert!(after_save.ends_with('\n'));

        // Corrupt `workspaces.ctmt` is moved aside to `.corrupt` and falls back to alphabetical.
        fs::write(profile.workspaces_path(), "order: (\n").expect("write corrupt ctmt");
        let loaded_corrupt = Workspaces::load(&profile);
        let ids_corrupt: Vec<&str> = loaded_corrupt.list().iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids_corrupt, vec!["alpha", "default", "dev", "research", "zebra"]);
        assert!(!profile.workspaces_path().exists());
        assert!(profile.dir().join("workspaces.ctmt.corrupt").exists());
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
                        icon: None,
                        color: None,
                    },
                    WorkspaceNode::Bookmark {
                        url: "https://example.com/a#two".to_string(),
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

    #[test]
    fn move_by_reorders_with_bounds_clamping_and_unknown_id() {
        let mut ws = Workspaces::new();
        assert!(!ws.move_by(DEFAULT_WORKSPACE_ID, 1));
        assert!(!ws.move_by("missing", 1));

        let b = ws.create("Beta").id.clone();
        let c = ws.create("Gamma").id.clone();
        fn ids(ws: &Workspaces) -> Vec<&str> {
            ws.list().iter().map(|w| w.id.as_str()).collect()
        }
        assert_eq!(ids(&ws), vec![DEFAULT_WORKSPACE_ID, b.as_str(), c.as_str()]);

        // Zero delta or already at edge returns false.
        assert!(!ws.move_by(&b, 0));
        assert!(!ws.move_by(DEFAULT_WORKSPACE_ID, -1));
        assert!(!ws.move_by(&c, 1));
        assert!(!ws.move_by("missing", -1));

        // Move down and up.
        assert!(ws.move_by(DEFAULT_WORKSPACE_ID, 1));
        assert_eq!(ids(&ws), vec![b.as_str(), DEFAULT_WORKSPACE_ID, c.as_str()]);

        assert!(ws.move_by(&c, -1));
        assert_eq!(ids(&ws), vec![b.as_str(), c.as_str(), DEFAULT_WORKSPACE_ID]);

        // Clamp large deltas to list bounds.
        assert!(ws.move_by(DEFAULT_WORKSPACE_ID, -10));
        assert_eq!(ids(&ws), vec![DEFAULT_WORKSPACE_ID, b.as_str(), c.as_str()]);

        assert!(ws.move_by(DEFAULT_WORKSPACE_ID, 10));
        assert_eq!(ids(&ws), vec![b.as_str(), c.as_str(), DEFAULT_WORKSPACE_ID]);
    }
}
