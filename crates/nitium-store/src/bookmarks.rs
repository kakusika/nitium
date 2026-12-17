//! URL-keyed page metadata dictionary (`pages.ctmt`).
//!
//! Stores cross-app metadata (`title`, `note`, `tags`, `added`) per URL. Collection
//! hierarchy and ordering live separately in `bookmarks.tmt` (`bookmarks_tree`).
//!
//! A note is Tomet prose, held as content and written as a `|` run, one line of the note per
//! line of the file:
//!
//! ```text
//! "https://example.com/": (
//!   title: Example
//!   note: | First line.
//!         | Second line.
//!   added: 2026-12-18T06:00:00Z
//! )
//! ```

use std::collections::BTreeMap;
use std::fs;
use std::io;

use cotomet::{Member, Scalar, Scope, Tuple, Value};
use tomet_ast::{Block, Inline, Paragraph, Text};

use nitium_core::input::{is_web_url, without_fragment};
use crate::profile::Profile;
use crate::storage;

const FILE_HEADER: &str = "::kind(nitium.pages, version: \"0.1.0\")";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub url: String,
    pub title: String,
    pub note: Option<String>,
    pub tags: Vec<String>,
    /// ISO 8601 UTC timestamp (e.g. `"2026-12-14T03:00:00Z"`).
    pub added: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Bookmarks {
    items: BTreeMap<String, Bookmark>,
}

pub use nitium_core::time::format_iso8601_utc;

impl Bookmarks {
    pub fn load(profile: &Profile) -> Self {
        let path = profile.pages_path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                eprintln!("nitium-core: cannot read {}: {err}", path.display());
                return Self::default();
            }
        };
        match Self::decode(&text) {
            Ok(bookmarks) => bookmarks,
            Err(err) => {
                let aside = storage::move_aside_corrupt(&path);
                eprintln!(
                    "nitium-core: {} is corrupt ({err}); moving it to {}",
                    path.display(),
                    aside.display()
                );
                Self::default()
            }
        }
    }

    pub fn save(&self, profile: &Profile) -> io::Result<()> {
        storage::save_text(&profile.pages_path(), &self.encode())
    }

    /// Returns all tags sorted by descending frequency then alphabetically.
    pub fn tags_with_counts(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for bm in self.items.values() {
            for tag in &bm.tags {
                let t = tag.trim();
                if !t.is_empty() {
                    *counts.entry(t.to_string()).or_insert(0) += 1;
                }
            }
        }
        let mut out: Vec<(String, usize)> = counts.into_iter().collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// Bookmarks in lexicographical URL order.
    pub fn iter(&self) -> impl Iterator<Item = &Bookmark> {
        self.items.values()
    }

    /// Bookmarks sorted by `added` ascending, breaking ties by `url`.
    pub fn items_by_added(&self) -> Vec<&Bookmark> {
        let mut out: Vec<&Bookmark> = self.items.values().collect();
        out.sort_by(|a, b| a.added.cmp(&b.added).then_with(|| a.url.cmp(&b.url)));
        out
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, url: &str) -> Option<&Bookmark> {
        self.items.get(without_fragment(url))
    }

    pub fn contains(&self, url: &str) -> bool {
        let url = without_fragment(url);
        is_web_url(url) && self.items.contains_key(url)
    }

    /// Adds a bookmark (stripping `#fragment`). Returns false for pages that cannot
    /// be bookmarked (blank pages…) and for pages that already are.
    pub fn add(&mut self, url: &str, title: &str, now: u64) -> bool {
        let url = without_fragment(url);
        if !is_web_url(url) || self.items.contains_key(url) {
            return false;
        }
        let title = normalize_title(title, url);
        self.items.insert(
            url.to_string(),
            Bookmark {
                url: url.to_string(),
                title,
                note: None,
                tags: Vec::new(),
                added: format_iso8601_utc(now),
            },
        );
        true
    }

    pub fn remove(&mut self, url: &str) -> bool {
        self.items.remove(without_fragment(url)).is_some()
    }

    /// Changes the display title of an existing bookmark. Returns false if not found.
    pub fn rename(&mut self, url: &str, new_title: &str) -> bool {
        let Some(item) = self.items.get_mut(without_fragment(url)) else {
            return false;
        };
        item.title = normalize_title(new_title, &item.url);
        true
    }

    /// Updates the note of an existing bookmark (`None` or empty clears it).
    pub fn set_note(&mut self, url: &str, note: Option<&str>) -> bool {
        let Some(item) = self.items.get_mut(without_fragment(url)) else {
            return false;
        };
        item.note = note.and_then(normalize_note);
        true
    }

    /// Updates the tags of an existing bookmark (trimmed and deduplicated).
    pub fn set_tags(&mut self, url: &str, tags: Vec<String>) -> bool {
        let Some(item) = self.items.get_mut(without_fragment(url)) else {
            return false;
        };
        item.tags = normalize_tags(tags);
        true
    }

    /// Removes every bookmark.
    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Bookmarks matching every whitespace-separated term of `query` across `url`,
    /// `title`, `note`, or `tags` (case-insensitive), in lexicographical URL order.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&Bookmark> {
        let query = query.trim().to_lowercase();
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let terms: Vec<&str> = query.split_whitespace().collect();
        self.items
            .values()
            .filter(|b| {
                let url = b.url.to_lowercase();
                let title = b.title.to_lowercase();
                let note = b.note.as_deref().unwrap_or("").to_lowercase();
                let tags: Vec<String> = b.tags.iter().map(|t| t.to_lowercase()).collect();
                terms.iter().all(|t| {
                    url.contains(t)
                        || title.contains(t)
                        || note.contains(t)
                        || tags.iter().any(|tag| tag.contains(t))
                })
            })
            .take(limit)
            .collect()
    }

    /// Adds the page if it is not bookmarked, removes it otherwise.
    /// Returns whether the page is bookmarked afterwards.
    pub fn toggle(&mut self, url: &str, title: &str, now: u64) -> bool {
        if self.contains(url) {
            self.remove(url);
            false
        } else {
            self.add(url, title, now)
        }
    }

    fn encode(&self) -> String {
        if self.items.is_empty() {
            return format!("{FILE_HEADER}\n");
        }
        let scope = Scope::from_entries(self.items.iter().map(|(url, bookmark)| {
            (
                url.clone(),
                Member::Value(Value::Tuple(bookmark_to_tuple(bookmark))),
            )
        }));
        format!("{FILE_HEADER}\n\n{}\n", cotomet::print_scope(&scope))
    }

    fn decode(text: &str) -> cotomet::Result<Self> {
        let doc = cotomet::parse_document(text)?;
        let mut items = BTreeMap::new();
        for (key, member) in doc.body.bindings().entries() {
            let url = without_fragment(key);
            if !is_web_url(url) {
                continue;
            }
            let Member::Value(Value::Tuple(tuple)) = member else {
                continue;
            };
            items.insert(url.to_string(), bookmark_from_tuple(url, tuple));
        }
        Ok(Self { items })
    }
}

fn bookmark_to_tuple(bookmark: &Bookmark) -> Tuple {
    let mut pairs = Vec::with_capacity(4);
    pairs.push((
        "title".to_string(),
        Value::Scalar(Scalar::Text(bookmark.title.clone())),
    ));
    if let Some(note) = bookmark.note.as_deref().and_then(normalize_note) {
        pairs.push(("note".to_string(), Value::Blocks(note_content(&note))));
    }
    if !bookmark.tags.is_empty() {
        let tag_values = bookmark
            .tags
            .iter()
            .map(|tag| Value::Scalar(Scalar::Text(tag.clone())));
        pairs.push((
            "tags".to_string(),
            Value::Tuple(Tuple::from_unnamed(tag_values)),
        ));
    }
    pairs.push((
        "added".to_string(),
        Value::Scalar(Scalar::Text(bookmark.added.clone())),
    ));
    Tuple::from_named(pairs)
}

fn bookmark_from_tuple(url: &str, tuple: &Tuple) -> Bookmark {
    let title = tuple
        .get("title")
        .and_then(Value::as_str)
        .map_or_else(|| url.to_string(), |t| normalize_title(t, url));
    let note = tuple
        .get("note")
        .and_then(Value::as_blocks)
        .map(note_text)
        .as_deref()
        .and_then(normalize_note);
    let tags = tuple
        .get("tags")
        .and_then(Value::as_tuple)
        .map(|t| {
            normalize_tags(
                t.unnamed()
                    .filter_map(Value::as_str)
                    .map(str::to_string),
            )
        })
        .unwrap_or_default();
    let added = tuple
        .get("added")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    Bookmark {
        url: url.to_string(),
        title,
        note,
        tags,
        added,
    }
}

fn normalize_title(title: &str, fallback_url: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        fallback_url.to_string()
    } else {
        trimmed.to_string()
    }
}

/// A note as content: its text read as Tomet prose. Text that is not Tomet (an unclosed `[`) is
/// kept as one paragraph of plain text, which the printer escapes.
fn note_content(note: &str) -> Vec<Block> {
    match tomet_ast_parser::parse_document(note) {
        Ok(doc) if doc.header.is_empty() && !doc.body.is_empty() => doc.body,
        _ => vec![Block::Paragraph(Paragraph::new(
            vec![Inline::Text(Text::new(note, Default::default()))],
            Default::default(),
        ))],
    }
}

/// A note's content as the text a person edits: the Tomet prose it holds.
fn note_text(content: &[Block]) -> String {
    tomet_printer::content_to_tmt(content, &tomet_config::PrinterConfig::default())
}

fn normalize_note(note: &str) -> Option<String> {
    let trimmed = note.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn normalize_tags(tags: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in tags {
        let tag = raw.trim();
        if !tag.is_empty() && !out.iter().any(|existing| existing == tag) {
            out.push(tag.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    #[test]
    fn iso8601_utc_formatting() {
        assert_eq!(format_iso8601_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_iso8601_utc(1_709_164_800), "2024-02-29T00:00:00Z");
        assert_eq!(format_iso8601_utc(1_709_251_199), "2024-02-29T23:59:59Z");
        assert_eq!(format_iso8601_utc(1_797_217_200), "2026-12-14T03:00:00Z");
    }

    #[test]
    fn add_contains_remove() {
        let mut bookmarks = Bookmarks::default();
        assert!(bookmarks.add("https://example.com/a", "A", 1));
        assert!(bookmarks.contains("https://example.com/a"));
        assert!(!bookmarks.add("https://example.com/a", "again", 2), "no duplicates");
        assert_eq!(bookmarks.len(), 1);
        assert!(bookmarks.remove("https://example.com/a"));
        assert!(!bookmarks.remove("https://example.com/a"));
        assert!(bookmarks.is_empty());
    }

    #[test]
    fn clear_removes_all() {
        let mut bookmarks = Bookmarks::default();
        bookmarks.add("https://a.test", "A", 1);
        bookmarks.add("https://b.test", "B", 2);
        assert_eq!(bookmarks.len(), 2);
        bookmarks.clear();
        assert!(bookmarks.is_empty());
    }

    #[test]
    fn fragments_are_stripped_on_store_and_lookup() {
        let mut bookmarks = Bookmarks::default();
        assert!(bookmarks.add("https://example.com/doc#section-1", "Doc", 1));
        assert!(!bookmarks.add("https://example.com/doc#section-2", "Doc 2", 2));
        let stored = bookmarks.get("https://example.com/doc").expect("stored");
        assert_eq!(stored.url, "https://example.com/doc");
        assert!(bookmarks.contains("https://example.com/doc#section-2"));
        assert!(bookmarks.remove("https://example.com/doc#top"));
        assert!(bookmarks.is_empty());
    }

    #[test]
    fn blank_and_internal_pages_are_not_bookmarkable() {
        let mut bookmarks = Bookmarks::default();
        assert!(!bookmarks.add("about:blank", "", 1));
        assert!(!bookmarks.add("data:text/html,hi", "", 1));
        assert!(!bookmarks.add("https://#frag", "", 1));
        assert!(!bookmarks.add("", "", 1));
        assert!(!bookmarks.toggle("about:blank", "", 1));
        assert!(!bookmarks.contains("about:blank"));
    }

    #[test]
    fn empty_title_falls_back_to_url() {
        let mut bookmarks = Bookmarks::default();
        bookmarks.add("https://example.com", "  ", 1);
        assert_eq!(
            bookmarks.get("https://example.com").expect("present").title,
            "https://example.com"
        );
    }

    #[test]
    fn items_by_added_orders_ascending_with_url_tiebreak() {
        let mut bookmarks = Bookmarks::default();
        bookmarks.add("https://c.test", "C", 20);
        bookmarks.add("https://b.test", "B", 10);
        bookmarks.add("https://a.test", "A", 10);
        let urls: Vec<&str> = bookmarks
            .items_by_added()
            .into_iter()
            .map(|b| b.url.as_str())
            .collect();
        assert_eq!(urls, ["https://a.test", "https://b.test", "https://c.test"]);
    }

    #[test]
    fn search_matches_url_title_note_and_tags() {
        let mut bookmarks = Bookmarks::default();
        bookmarks.add("https://docs.rs/serde", "Serde docs", 1);
        bookmarks.set_note("https://docs.rs/serde", Some("Serialization crate"));
        bookmarks.set_tags(
            "https://docs.rs/serde",
            vec!["  rust ".into(), "json".into(), "rust".into(), "  ".into()],
        );
        bookmarks.add("https://rust-lang.org", "Rust", 2);

        let found: Vec<&str> = bookmarks
            .search("RUST", 10)
            .iter()
            .map(|b| b.url.as_str())
            .collect();
        assert_eq!(found, ["https://docs.rs/serde", "https://rust-lang.org"]);

        let found: Vec<&str> = bookmarks
            .search("serialization json", 10)
            .iter()
            .map(|b| b.url.as_str())
            .collect();
        assert_eq!(found, ["https://docs.rs/serde"]);

        assert!(bookmarks.search("  ", 10).is_empty());
        assert_eq!(bookmarks.search("r", 1).len(), 1, "limit applies");
    }

    #[test]
    fn toggle_flips() {
        let mut bookmarks = Bookmarks::default();
        assert!(bookmarks.toggle("https://example.com", "E", 1));
        assert!(bookmarks.contains("https://example.com"));
        assert!(!bookmarks.toggle("https://example.com", "E", 2));
        assert!(!bookmarks.contains("https://example.com"));
    }

    #[test]
    fn rename_note_and_tags_modify_bookmark() {
        let mut bookmarks = Bookmarks::default();
        bookmarks.add("https://example.com", "Old Title", 1);
        assert!(bookmarks.rename("https://example.com", "New Title"));
        assert_eq!(bookmarks.get("https://example.com").unwrap().title, "New Title");

        assert!(!bookmarks.rename("https://nonexistent.com", "Title"));
        assert!(bookmarks.rename("https://example.com", "   "));
        assert_eq!(
            bookmarks.get("https://example.com").unwrap().title,
            "https://example.com"
        );

        assert!(bookmarks.set_note("https://example.com", Some("  useful  ")));
        assert_eq!(
            bookmarks.get("https://example.com").unwrap().note.as_deref(),
            Some("useful")
        );
        assert!(bookmarks.set_note("https://example.com", Some("   ")));
        assert_eq!(bookmarks.get("https://example.com").unwrap().note, None);
        assert!(!bookmarks.set_note("https://nonexistent.com", Some("x")));

        assert!(bookmarks.set_tags(
            "https://example.com",
            vec![" a ".into(), "b".into(), "a".into(), "".into()]
        ));
        assert_eq!(bookmarks.get("https://example.com").unwrap().tags, ["a", "b"]);
        assert!(!bookmarks.set_tags("https://nonexistent.com", vec!["a".into()]));
    }

    #[test]
    fn ctmt_format_uses_kind_header_sorted_urls_and_tuple_values() {
        let profile = Profile::from_dir(scratch_dir("bookmarks-format"));
        let mut bookmarks = Bookmarks::default();
        bookmarks.add("https://z.example/", "Zed", 1_797_217_200);
        bookmarks.add("https://a.example/", "Alpha", 0);
        bookmarks.set_note("https://a.example/", Some("First note"));
        bookmarks.set_tags("https://a.example/", vec!["rust".into(), "web".into()]);

        bookmarks.save(&profile).expect("save");
        let text = fs::read_to_string(profile.pages_path()).expect("read");

        assert!(text.starts_with(FILE_HEADER));
        assert!(text.ends_with('\n'));
        let pos_a = text.find("\"https://a.example/\"").expect("a entry");
        let pos_z = text.find("\"https://z.example/\"").expect("z entry");
        assert!(pos_a < pos_z, "entries should be sorted by URL:\n{text}");
        assert!(!text.contains('{'));
        assert!(text.contains("note: | First note"));
        assert!(text.contains("tags:"));

        assert_eq!(Bookmarks::load(&profile), bookmarks);
    }

    #[test]
    fn a_note_is_written_as_a_pipe_run_one_line_per_line() {
        let profile = Profile::from_dir(scratch_dir("bookmarks-note-run"));
        let mut bookmarks = Bookmarks::default();
        bookmarks.add("https://a.example/", "Alpha", 0);
        let note = "AI動画生成やばい。\nSecond line, with a ) and a `[x]`.\n\nA new paragraph.";
        bookmarks.set_note("https://a.example/", Some(note));

        bookmarks.save(&profile).expect("save");
        let text = fs::read_to_string(profile.pages_path()).expect("read");
        assert!(
            text.contains(
                "  note: | AI動画生成やばい。\n        | Second line, with a ) and a `[x]`.\n        |\n        | A new paragraph.\n"
            ),
            "{text}"
        );
        let loaded = Bookmarks::load(&profile);
        assert_eq!(
            loaded.get("https://a.example/").unwrap().note.as_deref(),
            Some(note)
        );
    }

    #[test]
    fn empty_bookmarks_saves_header_only_and_round_trips() {
        let profile = Profile::from_dir(scratch_dir("bookmarks-empty"));
        let bookmarks = Bookmarks::default();
        bookmarks.save(&profile).expect("save");
        let text = fs::read_to_string(profile.pages_path()).expect("read");
        assert_eq!(text, "::kind(nitium.pages, version: \"0.1.0\")\n");
        assert_eq!(Bookmarks::load(&profile), bookmarks);
    }

    #[test]
    fn corrupt_ctmt_file_is_moved_aside() {
        let profile = Profile::from_dir(scratch_dir("bookmarks-corrupt"));
        let path = profile.pages_path();
        fs::write(&path, "\"https://a.test\": (unclosed").expect("write");

        let loaded = Bookmarks::load(&profile);
        assert!(loaded.is_empty());
        assert!(!path.exists());
        assert_eq!(
            fs::read_to_string(profile.dir().join("pages.ctmt.corrupt")).expect("kept"),
            "\"https://a.test\": (unclosed"
        );
    }

    #[test]
    fn load_normalizes_hand_edited_entries_and_iter_is_url_sorted() {
        let profile = Profile::from_dir(scratch_dir("bookmarks-hand-edited"));
        let src = r#"::kind(nitium.bookmark, version: "0.1.0")

"about:blank": (title: "Blank", added: "2026-12-14T00:00:00Z")
"https://z.example/path#frag": (title: "   ", note: "  ", tags: (" a ", "b", "a", ""), added: "2026-12-14T03:00:00Z")
"https://a.example/": (added: "2026-12-14T01:00:00Z")
"#;
        fs::write(profile.pages_path(), src).expect("write");

        let loaded = Bookmarks::load(&profile);
        let urls: Vec<&str> = loaded.iter().map(|b| b.url.as_str()).collect();
        assert_eq!(urls, ["https://a.example/", "https://z.example/path"]);

        let a = loaded.get("https://a.example/").expect("a");
        assert_eq!(a.title, "https://a.example/");
        assert_eq!(a.note, None);
        assert!(a.tags.is_empty());
        assert_eq!(a.added, "2026-12-14T01:00:00Z");

        let z = loaded.get("https://z.example/path").expect("z");
        assert_eq!(z.title, "https://z.example/path");
        assert_eq!(z.note, None);
        assert_eq!(z.tags, ["a", "b"]);
        assert_eq!(z.added, "2026-12-14T03:00:00Z");
    }

    #[test]
    fn single_tag_round_trips_through_ctmt() {
        let profile = Profile::from_dir(scratch_dir("bookmarks-single-tag"));
        let mut bookmarks = Bookmarks::default();
        bookmarks.add("https://rust-lang.org/", "Rust", 1_797_217_200);
        bookmarks.set_tags("https://rust-lang.org/", vec!["rust".into()]);

        bookmarks.save(&profile).expect("save");
        let loaded = Bookmarks::load(&profile);
        assert_eq!(loaded, bookmarks);
        assert_eq!(
            loaded.get("https://rust-lang.org/").expect("present").tags,
            vec!["rust".to_string()]
        );
    }
}
