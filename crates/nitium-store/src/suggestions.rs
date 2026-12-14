//! Address-bar suggestion merging across bookmarks and browsing history.

use crate::bookmarks::Bookmarks;
use crate::history::History;

/// A single address-bar completion candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub title: String,
    pub url: String,
}

/// Collects up to `max` unique suggestions, prioritizing bookmarks before history.
pub fn collect(
    bookmarks: &Bookmarks,
    history: &History,
    query: &str,
    max: usize,
) -> Vec<Suggestion> {
    let mut out = Vec::with_capacity(max);
    let mut push = |title: &str, url: &str| {
        if out.len() >= max || out.iter().any(|s: &Suggestion| s.url == url) {
            return;
        }
        let title = if title.is_empty() { url } else { title };
        out.push(Suggestion {
            title: title.to_string(),
            url: url.to_string(),
        });
    };
    for bookmark in bookmarks.search(query, max) {
        push(&bookmark.title, &bookmark.url);
    }
    for entry in history.suggest(query, max) {
        push(&entry.title, &entry.url);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks_precede_history_and_deduplicate_by_url() {
        let mut bookmarks = Bookmarks::default();
        bookmarks.add("https://rust-lang.org/", "Rust", 100);
        bookmarks.add("https://example.com/", "", 101);

        let mut history = History::default();
        history.record_visit("https://rust-lang.org/", 200);
        history.set_title("https://rust-lang.org/", "Rust History");
        history.record_visit("https://docs.rs/", 201);
        history.set_title("https://docs.rs/", "Docs.rs");

        let suggestions = collect(&bookmarks, &history, "https", 8);
        assert_eq!(suggestions.len(), 3);
        assert_eq!(suggestions[0].url, "https://example.com/");
        assert_eq!(suggestions[0].title, "https://example.com/");
        assert_eq!(suggestions[1].url, "https://rust-lang.org/");
        assert_eq!(suggestions[1].title, "Rust");
        assert_eq!(suggestions[2].url, "https://docs.rs/");
        assert_eq!(suggestions[2].title, "Docs.rs");
    }
}
