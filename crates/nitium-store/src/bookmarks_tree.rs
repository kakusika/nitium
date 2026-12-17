//! Bookmark collection hierarchy (`bookmarks.tmt`).
//!
//! Represents Raindrop-style nested collections as native Tomet sections (`=[]`, `==[]`, `===[]`)
//! containing `@bookmark("url")` entries. Top-level bookmarks outside any section belong to
//! "Unsorted". Per-URL metadata (`title`, `note`, `tags`, `added`) lives separately in `pages.ctmt`.

use std::collections::HashSet;
use std::fs;
use std::io;

use tomet_ast::{
    Attribute, Block, Data, Document, Element, EntryKey, Inline, Member, Name, Placement,
    PlainValue, Section, Text, Tuple, Value,
};

use nitium_core::input::{is_web_url, without_fragment};

use crate::bookmarks::Bookmarks;
use crate::profile::Profile;
use crate::storage;

const BOOKMARKS_KIND: &str = "nitium.bookmarks";
const BOOKMARKS_VERSION: &str = "0.1.0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionEntry {
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BookmarkTreeNode {
    Item {
        url: String,
    },
    Collection {
        name: String,
        children: Vec<BookmarkTreeNode>,
    },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BookmarkTree {
    pub items: Vec<BookmarkTreeNode>,
}

impl BookmarkTree {
    pub fn load(profile: &Profile) -> Self {
        let path = profile.bookmarks_tree_path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                eprintln!("nitium-store: cannot read {}: {err}", path.display());
                return Self::default();
            }
        };
        match Self::decode(&text) {
            Ok(tree) => tree,
            Err(err) => {
                let aside = storage::move_aside_corrupt(&path);
                eprintln!(
                    "nitium-store: {} is corrupt ({err}); moving it to {}",
                    path.display(),
                    aside.display()
                );
                Self::default()
            }
        }
    }

    pub fn save(&self, profile: &Profile) -> io::Result<()> {
        storage::save_text(&profile.bookmarks_tree_path(), &self.encode())
    }

    /// Reconciles the collection tree with `pages.ctmt`:
    /// - Removes URLs that no longer exist in `pages`.
    /// - Adds any URL present in `pages` but missing from the tree to root (Unsorted).
    pub fn reconcile_with_pages(&mut self, pages: &Bookmarks) -> bool {
        let mut changed = prune_missing(&mut self.items, pages);
        let existing: HashSet<String> = self.all_urls().into_iter().collect();
        for bm in pages.items_by_added() {
            let norm = without_fragment(&bm.url);
            if !existing.contains(norm) {
                self.add_url(norm, None);
                changed = true;
            }
        }
        changed
    }

    pub fn all_urls(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        collect_urls(&self.items, &mut out, &mut seen);
        out
    }

    /// Returns URLs directly at the root (Unsorted).
    pub fn unsorted_urls(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for node in &self.items {
            if let BookmarkTreeNode::Item { url } = node {
                let norm = without_fragment(url);
                if seen.insert(norm.to_string()) {
                    out.push(norm.to_string());
                }
            }
        }
        out
    }

    pub fn unsorted_count(&self) -> usize {
        self.unsorted_urls().len()
    }

    /// Returns URLs under `collection_path` (including nested subcollections).
    pub fn urls_in_collection(&self, collection_path: &str) -> Vec<String> {
        let segments: Vec<&str> = collection_path.split('/').filter(|s| !s.is_empty()).collect();
        let Some(children) = find_collection_children(&self.items, &segments) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        collect_urls(children, &mut out, &mut seen);
        out
    }

    /// Returns the collection path owning `url` (`None` = Unsorted or not in tree).
    pub fn collection_of(&self, url: &str) -> Option<String> {
        find_collection_of(&self.items, None, without_fragment(url))
    }

    /// Adds `url` to `collection_path` (`None` = Unsorted) if not already present anywhere.
    pub fn add_url(&mut self, url: &str, collection_path: Option<&str>) -> bool {
        let norm = without_fragment(url);
        if !is_web_url(norm) {
            return false;
        }
        if self.all_urls().iter().any(|u| u == norm) {
            return false;
        }
        let item = BookmarkTreeNode::Item {
            url: norm.to_string(),
        };
        match collection_path.map(str::trim).filter(|s| !s.is_empty()) {
            None => {
                let pos = self
                    .items
                    .iter()
                    .position(|n| matches!(n, BookmarkTreeNode::Collection { .. }))
                    .unwrap_or(self.items.len());
                self.items.insert(pos, item);
                true
            }
            Some(path) => {
                let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
                if let Some(children) = find_collection_children_mut(&mut self.items, &segments) {
                    let pos = children
                        .iter()
                        .position(|n| matches!(n, BookmarkTreeNode::Collection { .. }))
                        .unwrap_or(children.len());
                    children.insert(pos, item);
                    true
                } else {
                    let pos = self
                        .items
                        .iter()
                        .position(|n| matches!(n, BookmarkTreeNode::Collection { .. }))
                        .unwrap_or(self.items.len());
                    self.items.insert(pos, item);
                    true
                }
            }
        }
    }

    pub fn remove_url(&mut self, url: &str) -> bool {
        remove_url_from(&mut self.items, without_fragment(url))
    }

    /// Moves `url` into `dest_collection` (`None` = Unsorted). Adds it if not yet in tree.
    pub fn move_url(&mut self, url: &str, dest_collection: Option<&str>) -> bool {
        let norm = without_fragment(url);
        if !is_web_url(norm) {
            return false;
        }
        let item = take_url_node(&mut self.items, norm).unwrap_or_else(|| BookmarkTreeNode::Item {
            url: norm.to_string(),
        });
        match dest_collection.map(str::trim).filter(|s| !s.is_empty()) {
            None => {
                let pos = self
                    .items
                    .iter()
                    .position(|n| matches!(n, BookmarkTreeNode::Collection { .. }))
                    .unwrap_or(self.items.len());
                self.items.insert(pos, item);
                true
            }
            Some(path) => {
                let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
                if let Some(children) = find_collection_children_mut(&mut self.items, &segments) {
                    let pos = children
                        .iter()
                        .position(|n| matches!(n, BookmarkTreeNode::Collection { .. }))
                        .unwrap_or(children.len());
                    children.insert(pos, item);
                    true
                } else {
                    self.items.push(item);
                    false
                }
            }
        }
    }

    pub fn collection_entries(&self) -> Vec<CollectionEntry> {
        let mut out = Vec::new();
        collect_collection_entries(&self.items, None, 0, &mut out);
        out
    }

    pub fn create_collection(&mut self, parent_path: Option<&str>, name: &str) -> Option<String> {
        let base = {
            let t = name.trim();
            if t.is_empty() { "Collection" } else { t }
        };
        let parent_clean = parent_path.map(str::trim).filter(|s| !s.is_empty());
        let target_vec = match parent_clean {
            None => &mut self.items,
            Some(path) => {
                let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
                find_collection_children_mut(&mut self.items, &segs)?
            }
        };
        let unique = unique_collection_name(target_vec, base);
        target_vec.push(BookmarkTreeNode::Collection {
            name: unique.clone(),
            children: Vec::new(),
        });
        Some(match parent_clean {
            None => unique,
            Some(p) => format!("{p}/{unique}"),
        })
    }

    pub fn rename_collection(&mut self, path: &str, new_name: &str) -> bool {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segs.is_empty() {
            return false;
        }
        rename_collection_by_segments(&mut self.items, &segs, trimmed)
    }

    /// Deletes the collection at `path`, rescuing any bookmarks inside to Unsorted.
    pub fn delete_collection(&mut self, path: &str) -> bool {
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segs.is_empty() {
            return false;
        }
        let mut rescued = Vec::new();
        let deleted = delete_collection_by_segments(&mut self.items, &segs, &mut rescued);
        if deleted {
            let pos = self
                .items
                .iter()
                .position(|n| matches!(n, BookmarkTreeNode::Collection { .. }))
                .unwrap_or(self.items.len());
            for (i, bm) in rescued.into_iter().enumerate() {
                self.items.insert(pos + i, bm);
            }
        }
        deleted
    }

    /// Moves a collection into `dest_parent` (`None` = root), preventing cycles.
    pub fn move_collection(
        &mut self,
        src_path: &str,
        dest_parent: Option<&str>,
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
        let dest_clean = dest_parent
            .map(|p| {
                p.split('/')
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .filter(|s| !s.is_empty());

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
            let segs: Vec<&str> = dest.split('/').collect();
            find_collection_children_mut(&mut self.items, &segs)?;
        }

        let src_refs: Vec<&str> = src_segments.iter().map(String::as_str).collect();
        let mut moved = take_collection_node(&mut self.items, &src_refs)?;

        let dest_vec = match dest_clean.as_deref() {
            None => &mut self.items,
            Some(dest) => {
                let segs: Vec<&str> = dest.split('/').collect();
                find_collection_children_mut(&mut self.items, &segs)?
            }
        };
        let new_name = if let BookmarkTreeNode::Collection { ref mut name, .. } = moved {
            let unique = unique_collection_name(dest_vec, name);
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

    pub fn encode(&self) -> String {
        let kind_args = Tuple::try_from_parts(
            [text_val(BOOKMARKS_KIND)],
            [(
                EntryKey::Name("version".to_string()),
                Member::Value(text_val(BOOKMARKS_VERSION)),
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
        let body = build_blocks(&self.items, 1);
        let doc = Document::new(vec![kind_decl], body, Default::default());
        tomet_printer::document_to_tmt_with_config(&doc, &crate::tmt_layout::printer_config(&[]))
    }

    pub fn decode(text: &str) -> tomet_ast_parser::Result<Self> {
        let doc = tomet_ast_parser::parse_document(text)?;
        Ok(Self {
            items: parse_blocks(&doc.body),
        })
    }
}

fn text_val(s: &str) -> Value {
    Value::from(cotomet::Scalar::Text(s.to_string()))
}

fn build_blocks(nodes: &[BookmarkTreeNode], level: usize) -> Vec<Block> {
    // A level's bookmarks come before its collections, one `@bookmark` per line.
    let bookmarks = nodes.iter().filter_map(|node| match node {
        BookmarkTreeNode::Item { url } => Some(build_bookmark_element(url)),
        BookmarkTreeNode::Collection { .. } => None,
    });
    let mut blocks: Vec<Block> = crate::tmt_layout::element_lines(bookmarks)
        .into_iter()
        .collect();
    for node in nodes {
        if let BookmarkTreeNode::Collection { name, children } = node {
            let mut sec = Section::new(
                level,
                vec![Inline::Text(Text::new(name.as_str(), Default::default()))],
                Default::default(),
            );
            sec.blocks = build_blocks(children, level + 1);
            blocks.push(Block::Section(sec));
        }
    }
    blocks
}

fn build_bookmark_element(url: &str) -> Element {
    let args =
        Tuple::try_from_parts([text_val(url)], std::iter::empty()).expect("single positional arg");
    Element {
        name: Name::bare("bookmark"),
        placement: Placement::Inline,
        data: Data {
            args: Some(args),
            ..Default::default()
        },
        content: None,
        id: None,
        connects: Vec::new(),
        span: Default::default(),
    }
}

fn parse_blocks(blocks: &[Block]) -> Vec<BookmarkTreeNode> {
    let mut out = Vec::new();
    for block in blocks {
        match block {
            Block::Element(el) => {
                if let Some(item) = parse_element(el) {
                    out.push(item);
                }
            }
            Block::Section(sec) => {
                let mut name = String::new();
                for inline in &sec.title {
                    match inline {
                        Inline::Text(t) => name.push_str(&t.value),
                        Inline::SoftBreak(_) => name.push(' '),
                        _ => {}
                    }
                }
                let name = name.trim().to_string();
                out.push(BookmarkTreeNode::Collection {
                    name: if name.is_empty() {
                        "Collection".into()
                    } else {
                        name
                    },
                    children: parse_blocks(&sec.blocks),
                });
            }
            Block::Paragraph(p) => {
                for inline in &p.content {
                    if let Inline::Element(el) = inline
                        && let Some(item) = parse_element(el)
                    {
                        out.push(item);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn parse_element(el: &Element) -> Option<BookmarkTreeNode> {
    if !el.name.is_bare_named("bookmark") {
        return None;
    }
    let args = el.data.args.as_ref()?;
    let val = args.nth_unnamed(0).or_else(|| args.get("0"))?;
    let PlainValue::Text(raw) = val.to_plain().ok()? else {
        return None;
    };
    let norm = without_fragment(raw.trim());
    if !is_web_url(norm) {
        return None;
    }
    Some(BookmarkTreeNode::Item {
        url: norm.to_string(),
    })
}

fn prune_missing(nodes: &mut Vec<BookmarkTreeNode>, pages: &Bookmarks) -> bool {
    let mut changed = false;
    let mut idx = 0;
    while idx < nodes.len() {
        match &mut nodes[idx] {
            BookmarkTreeNode::Item { url } => {
                if !pages.contains(url) {
                    nodes.remove(idx);
                    changed = true;
                } else {
                    idx += 1;
                }
            }
            BookmarkTreeNode::Collection { children, .. } => {
                if prune_missing(children, pages) {
                    changed = true;
                }
                idx += 1;
            }
        }
    }
    changed
}

fn collect_urls(nodes: &[BookmarkTreeNode], out: &mut Vec<String>, seen: &mut HashSet<String>) {
    for node in nodes {
        match node {
            BookmarkTreeNode::Item { url } => {
                let norm = without_fragment(url);
                if seen.insert(norm.to_string()) {
                    out.push(norm.to_string());
                }
            }
            BookmarkTreeNode::Collection { children, .. } => collect_urls(children, out, seen),
        }
    }
}

fn count_urls(nodes: &[BookmarkTreeNode]) -> usize {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    collect_urls(nodes, &mut out, &mut seen);
    out.len()
}

fn collect_collection_entries(
    nodes: &[BookmarkTreeNode],
    parent: Option<&str>,
    depth: usize,
    out: &mut Vec<CollectionEntry>,
) {
    for node in nodes {
        if let BookmarkTreeNode::Collection { name, children } = node {
            let path = match parent {
                Some(p) => format!("{p}/{name}"),
                None => name.clone(),
            };
            out.push(CollectionEntry {
                path: path.clone(),
                name: name.clone(),
                depth,
                count: count_urls(children),
            });
            collect_collection_entries(children, Some(&path), depth + 1, out);
        }
    }
}

fn find_collection_of(
    nodes: &[BookmarkTreeNode],
    current: Option<&str>,
    target_url: &str,
) -> Option<String> {
    for node in nodes {
        match node {
            BookmarkTreeNode::Item { url } if without_fragment(url) == target_url => {
                return current.map(str::to_string);
            }
            BookmarkTreeNode::Collection { name, children } => {
                let next = match current {
                    Some(p) => format!("{p}/{name}"),
                    None => name.clone(),
                };
                if let Some(found) = find_collection_of(children, Some(&next), target_url) {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}

fn find_collection_children<'a>(
    nodes: &'a [BookmarkTreeNode],
    segments: &[&str],
) -> Option<&'a [BookmarkTreeNode]> {
    let (&first, rest) = segments.split_first()?;
    for node in nodes {
        if let BookmarkTreeNode::Collection { name, children } = node
            && name == first
        {
            if rest.is_empty() {
                return Some(children);
            }
            return find_collection_children(children, rest);
        }
    }
    None
}

fn find_collection_children_mut<'a>(
    nodes: &'a mut Vec<BookmarkTreeNode>,
    segments: &[&str],
) -> Option<&'a mut Vec<BookmarkTreeNode>> {
    let (&first, rest) = segments.split_first()?;
    for node in nodes {
        if let BookmarkTreeNode::Collection { name, children } = node
            && name == first
        {
            if rest.is_empty() {
                return Some(children);
            }
            return find_collection_children_mut(children, rest);
        }
    }
    None
}

fn unique_collection_name(siblings: &[BookmarkTreeNode], base: &str) -> String {
    let exists = |cand: &str| {
        siblings
            .iter()
            .any(|n| matches!(n, BookmarkTreeNode::Collection { name, .. } if name == cand))
    };
    if !exists(base) {
        return base.to_string();
    }
    for n in 2..=9999 {
        let cand = format!("{base} {n}");
        if !exists(&cand) {
            return cand;
        }
    }
    format!("{base} copy")
}

fn rename_collection_by_segments(
    nodes: &mut [BookmarkTreeNode],
    segments: &[&str],
    new_name: &str,
) -> bool {
    let Some((&first, rest)) = segments.split_first() else {
        return false;
    };
    if rest.is_empty() {
        let duplicate = nodes
            .iter()
            .any(|n| matches!(n, BookmarkTreeNode::Collection { name, .. } if name == new_name && name != first));
        if duplicate {
            return false;
        }
        for node in nodes {
            if let BookmarkTreeNode::Collection { name, .. } = node
                && name == first
            {
                *name = new_name.to_string();
                return true;
            }
        }
        return false;
    }
    for node in nodes {
        if let BookmarkTreeNode::Collection { name, children } = node
            && name == first
        {
            return rename_collection_by_segments(children, rest, new_name);
        }
    }
    false
}

fn collect_all_items(nodes: Vec<BookmarkTreeNode>, out: &mut Vec<BookmarkTreeNode>) {
    for node in nodes {
        match node {
            bm @ BookmarkTreeNode::Item { .. } => out.push(bm),
            BookmarkTreeNode::Collection { children, .. } => collect_all_items(children, out),
        }
    }
}

fn delete_collection_by_segments(
    nodes: &mut Vec<BookmarkTreeNode>,
    segments: &[&str],
    rescued: &mut Vec<BookmarkTreeNode>,
) -> bool {
    let Some((&first, rest)) = segments.split_first() else {
        return false;
    };
    for idx in 0..nodes.len() {
        let matches = matches!(&nodes[idx], BookmarkTreeNode::Collection { name, .. } if name == first);
        if matches {
            if rest.is_empty() {
                if let BookmarkTreeNode::Collection { children, .. } = nodes.remove(idx) {
                    collect_all_items(children, rescued);
                }
                return true;
            }
            if let BookmarkTreeNode::Collection { children, .. } = &mut nodes[idx] {
                return delete_collection_by_segments(children, rest, rescued);
            }
        }
    }
    false
}

fn remove_url_from(nodes: &mut Vec<BookmarkTreeNode>, target: &str) -> bool {
    let mut removed = false;
    let mut idx = 0;
    while idx < nodes.len() {
        match &mut nodes[idx] {
            BookmarkTreeNode::Item { url } if without_fragment(url) == target => {
                nodes.remove(idx);
                removed = true;
            }
            BookmarkTreeNode::Collection { children, .. } => {
                if remove_url_from(children, target) {
                    removed = true;
                }
                idx += 1;
            }
            _ => idx += 1,
        }
    }
    removed
}

fn take_url_node(nodes: &mut Vec<BookmarkTreeNode>, target: &str) -> Option<BookmarkTreeNode> {
    for idx in 0..nodes.len() {
        match &mut nodes[idx] {
            BookmarkTreeNode::Item { url } if without_fragment(url) == target => {
                return Some(nodes.remove(idx));
            }
            BookmarkTreeNode::Collection { children, .. } => {
                if let Some(found) = take_url_node(children, target) {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}

fn take_collection_node(
    nodes: &mut Vec<BookmarkTreeNode>,
    segments: &[&str],
) -> Option<BookmarkTreeNode> {
    let (&first, rest) = segments.split_first()?;
    for idx in 0..nodes.len() {
        let matches = matches!(&nodes[idx], BookmarkTreeNode::Collection { name, .. } if name == first);
        if matches {
            if rest.is_empty() {
                return Some(nodes.remove(idx));
            }
            if let BookmarkTreeNode::Collection { children, .. } = &mut nodes[idx] {
                return take_collection_node(children, rest);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collections_tmt_round_trip_and_cycle_guard() {
        let mut tree = BookmarkTree::default();
        tree.add_url("https://example.com/unsorted", None);
        let c1 = tree.create_collection(None, "Research").unwrap();
        let c2 = tree.create_collection(Some(&c1), "Papers").unwrap();
        tree.add_url("https://arxiv.org/abs/1", Some(&c2));

        assert_eq!(tree.unsorted_count(), 1);
        assert_eq!(
            tree.collection_of("https://arxiv.org/abs/1").as_deref(),
            Some("Research/Papers")
        );
        assert!(tree.move_collection("Research", Some("Research/Papers")).is_none());

        tree.add_url("https://example.com/second", None);
        let tmt = tree.encode();
        assert_eq!(
            tmt,
            "::kind(nitium.bookmarks, version: 0.1.0)\n\
             \n\
             @bookmark(\"https://example.com/unsorted\")\n\
             @bookmark(\"https://example.com/second\")\n\
             \n\
             =[Research]\n\
             \n\
             ==[Papers]\n\
             \n\
             @bookmark(\"https://arxiv.org/abs/1\")\n"
        );

        let decoded = BookmarkTree::decode(&tmt).unwrap();
        assert_eq!(decoded.all_urls().len(), 3);
        assert_eq!(
            decoded.collection_of("https://arxiv.org/abs/1").as_deref(),
            Some("Research/Papers")
        );
    }
}
