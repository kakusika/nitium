//! Browsing history (`history.db`, SQLite WAL) and address bar suggestions.

use std::fs;
use std::io;
use std::path::Path;

use rusqlite::{Connection, params};

use crate::input::{is_web_url, without_fragment};
use crate::profile::Profile;
use crate::storage;

const SCHEMA_VERSION: u32 = 1;

/// Oldest entries are dropped beyond this many pages.
const MAX_ENTRIES: usize = 5000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visits: u32,
    /// Unix seconds.
    pub last_visit: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct History {
    entries: Vec<HistoryEntry>,
    /// The page recorded last, so redirects and in-page navigation (`#fragment`,
    /// repeated URL notifications) do not inflate the visit count.
    last_recorded: Option<String>,
}

impl History {
    pub fn load(profile: &Profile) -> Self {
        let path = profile.history_path();
        if !path.exists() {
            return Self::default();
        }

        match load_from_db(&path) {
            Ok(history) => history,
            Err(err) => {
                let aside = storage::move_aside_corrupt(&path);
                for suffix in ["-wal", "-shm"] {
                    let sibling = storage::sibling_with_suffix(&path, suffix);
                    if sibling.exists() {
                        storage::move_aside_corrupt(&sibling);
                    }
                }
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
        let path = profile.history_path();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        save_to_db(&path, self).map_err(io::Error::other)
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    /// Records that the user is now on `url`. Non-page URLs are ignored.
    pub fn record_visit(&mut self, url: &str, now: u64) {
        if !is_web_url(url) {
            return;
        }
        let key = without_fragment(url);
        if self.last_recorded.as_deref() == Some(key) {
            return;
        }
        self.last_recorded = Some(key.to_string());

        match self.entries.iter_mut().find(|e| without_fragment(&e.url) == key) {
            Some(entry) => {
                entry.visits = entry.visits.saturating_add(1);
                entry.last_visit = now;
            }
            None => {
                self.entries.push(HistoryEntry {
                    url: key.to_string(),
                    title: String::new(),
                    visits: 1,
                    last_visit: now,
                });
                if self.entries.len() > MAX_ENTRIES {
                    self.entries.sort_by(|a, b| b.last_visit.cmp(&a.last_visit));
                    self.entries.truncate(MAX_ENTRIES);
                }
            }
        }
    }

    /// Remembers the title of a page the history already knows.
    pub fn set_title(&mut self, url: &str, title: &str) {
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        let key = without_fragment(url);
        if let Some(entry) = self.entries.iter_mut().find(|e| without_fragment(&e.url) == key) {
            entry.title = title.to_string();
        }
    }

    /// Removes a single page from history by URL. Returns true if removed.
    pub fn remove(&mut self, url: &str) -> bool {
        let key = without_fragment(url);
        let before = self.entries.len();
        self.entries.retain(|e| without_fragment(&e.url) != key);
        if self.last_recorded.as_deref() == Some(key) {
            self.last_recorded = None;
        }
        self.entries.len() != before
    }

    /// Returns history entries ordered by most recent visit first, up to `limit`.
    pub fn recent(&self, limit: usize) -> Vec<&HistoryEntry> {
        let mut sorted: Vec<&HistoryEntry> = self.entries.iter().collect();
        sorted.sort_by(|a, b| b.last_visit.cmp(&a.last_visit));
        sorted.into_iter().take(limit).collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.last_recorded = None;
    }

    /// Pages matching every whitespace-separated term of `query` (in the URL or the
    /// title, case-insensitive), best first: sites whose address starts with the
    /// query, then most visited, then most recent.
    pub fn suggest(&self, query: &str, limit: usize) -> Vec<&HistoryEntry> {
        let query = query.trim().to_lowercase();
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let terms: Vec<&str> = query.split_whitespace().collect();

        let mut matches: Vec<(&HistoryEntry, bool)> = self
            .entries
            .iter()
            .filter_map(|entry| {
                let url = entry.url.to_lowercase();
                let title = entry.title.to_lowercase();
                let all_terms = terms.iter().all(|t| url.contains(t) || title.contains(t));
                all_terms.then(|| (entry, address_starts_with(&url, &query)))
            })
            .collect();
        matches.sort_by(|(a, a_prefix), (b, b_prefix)| {
            b_prefix
                .cmp(a_prefix)
                .then(b.visits.cmp(&a.visits))
                .then(b.last_visit.cmp(&a.last_visit))
        });
        matches.into_iter().take(limit).map(|(entry, _)| entry).collect()
    }
}

/// `example.com/x` starts with `exa` once the scheme and a leading `www.` are ignored.
fn address_starts_with(lower_url: &str, lower_query: &str) -> bool {
    let rest = lower_url
        .split_once("://")
        .map_or(lower_url, |(_, rest)| rest);
    rest.strip_prefix("www.").unwrap_or(rest).starts_with(lower_query)
}

fn open_and_init(path: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;

    let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version < SCHEMA_VERSION {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS history (
                 url         TEXT PRIMARY KEY,
                 title       TEXT NOT NULL DEFAULT '',
                 visits      INTEGER NOT NULL DEFAULT 1,
                 last_visit  INTEGER NOT NULL DEFAULT 0
             );

             CREATE INDEX IF NOT EXISTS idx_history_last_visit
                 ON history (last_visit DESC);",
        )?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    }

    Ok(conn)
}

fn load_from_db(path: &Path) -> rusqlite::Result<History> {
    let conn = open_and_init(path)?;
    let mut stmt = conn.prepare(
        "SELECT url, title, visits, last_visit
         FROM history
         ORDER BY last_visit DESC
         LIMIT ?1",
    )?;
    let entries: Vec<HistoryEntry> = stmt
        .query_map(params![MAX_ENTRIES as i64], |row| {
            let visits_raw: i64 = row.get(2)?;
            let last_visit_raw: i64 = row.get(3)?;
            Ok(HistoryEntry {
                url: row.get(0)?,
                title: row.get(1)?,
                visits: visits_raw.clamp(0, u32::MAX as i64) as u32,
                last_visit: last_visit_raw.max(0) as u64,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|entry| is_web_url(&entry.url))
        .collect();

    Ok(History {
        entries,
        last_recorded: None,
    })
}

fn save_to_db(path: &Path, history: &History) -> rusqlite::Result<()> {
    let mut conn = open_and_init(path)?;
    let tx = conn.transaction()?;

    tx.execute("DELETE FROM history", [])?;
    {
        let mut insert = tx.prepare(
            "INSERT OR REPLACE INTO history (url, title, visits, last_visit)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for entry in &history.entries {
            let last_visit = i64::try_from(entry.last_visit).unwrap_or(i64::MAX);
            insert.execute(params![
                entry.url,
                entry.title,
                i64::from(entry.visits),
                last_visit,
            ])?;
        }
    }

    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    fn urls<'a>(entries: &[&'a HistoryEntry]) -> Vec<&'a str> {
        entries.iter().map(|e| e.url.as_str()).collect()
    }

    #[test]
    fn records_and_counts_visits() {
        let mut history = History::default();
        history.record_visit("https://a.test/", 1);
        history.record_visit("https://b.test/", 2);
        history.record_visit("https://a.test/", 3);
        assert_eq!(history.entries().len(), 2);
        let a = &history.entries()[0];
        assert_eq!((a.visits, a.last_visit), (2, 3));
    }

    #[test]
    fn repeated_notifications_and_fragments_count_once() {
        let mut history = History::default();
        history.record_visit("https://a.test/doc", 1);
        history.record_visit("https://a.test/doc", 1);
        history.record_visit("https://a.test/doc#intro", 2);
        assert_eq!(history.entries()[0].visits, 1);
        assert_eq!(history.entries()[0].url, "https://a.test/doc");
    }

    #[test]
    fn ignores_non_pages() {
        let mut history = History::default();
        history.record_visit("about:blank", 1);
        history.record_visit("data:text/html,x", 1);
        assert!(history.entries().is_empty());
    }

    #[test]
    fn titles_attach_to_known_pages_only() {
        let mut history = History::default();
        history.set_title("https://nowhere.test/", "Ghost");
        assert!(history.entries().is_empty());
        history.record_visit("https://a.test/", 1);
        history.set_title("https://a.test/#frag", "  A page ");
        history.set_title("https://a.test/", "   ");
        assert_eq!(history.entries()[0].title, "A page");
    }

    #[test]
    fn suggestions_match_url_and_title_terms() {
        let mut history = History::default();
        history.record_visit("https://docs.rs/serde", 1);
        history.set_title("https://docs.rs/serde", "serde - Rust");
        history.record_visit("https://example.com/", 2);
        assert_eq!(urls(&history.suggest("rust serde", 5)), ["https://docs.rs/serde"]);
        assert!(history.suggest("nothing", 5).is_empty());
        assert!(history.suggest("   ", 5).is_empty());
        assert!(history.suggest("docs", 0).is_empty());
    }

    #[test]
    fn suggestions_rank_prefix_then_visits_then_recency() {
        let mut history = History::default();
        // Contains "ex" only in the path; most visited.
        for t in 1..=5 {
            history.record_visit("https://other.test/ex", t);
            history.record_visit("https://zzz.test/", t);
        }
        history.record_visit("https://www.example.com/", 10);
        history.record_visit("https://zzz.test/", 11);
        history.record_visit("https://example.org/", 12);
        history.record_visit("https://zzz.test/", 13);
        let found = history.suggest("ex", 10);
        // Address-prefix matches first (more recent one first on equal visits), then the rest.
        assert_eq!(
            urls(&found),
            ["https://example.org/", "https://www.example.com/", "https://other.test/ex"]
        );
    }

    #[test]
    fn suggestion_limit_applies() {
        let mut history = History::default();
        for i in 0..10 {
            history.record_visit(&format!("https://site{i}.test/"), i);
        }
        assert_eq!(history.suggest("site", 3).len(), 3);
    }

    #[test]
    fn history_is_capped() {
        let mut history = History::default();
        for i in 0..(MAX_ENTRIES as u64 + 10) {
            history.record_visit(&format!("https://site{i}.test/"), i);
        }
        assert_eq!(history.entries().len(), MAX_ENTRIES);
        // The oldest were dropped.
        assert!(history.entries().iter().all(|e| e.last_visit >= 10));
    }

    #[test]
    fn clear_forgets_everything() {
        let mut history = History::default();
        history.record_visit("https://a.test/", 1);
        history.clear();
        assert!(history.entries().is_empty());
        history.record_visit("https://a.test/", 2);
        assert_eq!(history.entries().len(), 1);
    }

    #[test]
    fn remove_and_recent() {
        let mut history = History::default();
        history.record_visit("https://a.test/", 10);
        history.record_visit("https://b.test/", 30);
        history.record_visit("https://c.test/", 20);

        let recents = history.recent(2);
        assert_eq!(recents.len(), 2);
        assert_eq!(recents[0].url, "https://b.test/");
        assert_eq!(recents[1].url, "https://c.test/");

        assert!(history.remove("https://b.test/"));
        assert!(!history.remove("https://nonexistent.test/"));
        assert_eq!(history.entries().len(), 2);
        assert_eq!(history.recent(5)[0].url, "https://c.test/");
    }

    #[test]
    fn round_trip() {
        let profile = Profile::from_dir(scratch_dir("history-roundtrip"));
        let mut history = History::default();
        history.record_visit("https://a.test/", 1);
        history.set_title("https://a.test/", "A");
        history.save(&profile).expect("save");
        assert_eq!(History::load(&profile).entries(), history.entries());
    }

    #[test]
    fn missing_db_returns_default_without_creating_file() {
        let profile = Profile::from_dir(scratch_dir("history-missing"));
        let history = History::load(&profile);
        assert!(history.entries().is_empty());
        assert!(!profile.history_path().exists());
    }

    #[test]
    fn verifies_wal_journal_mode_and_user_version() {
        let profile = Profile::from_dir(scratch_dir("history-pragmas"));
        let mut history = History::default();
        history.record_visit("https://a.test/", 1);
        history.save(&profile).expect("save");

        let conn = Connection::open(profile.history_path()).expect("open");
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .expect("journal_mode");
        let version: u32 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("user_version");

        assert_eq!(mode.to_lowercase(), "wal");
        assert_eq!(version, 1);
    }

    #[test]
    fn corrupt_db_is_moved_aside_and_returns_default() {
        let profile = Profile::from_dir(scratch_dir("history-corrupt"));
        let db_path = profile.history_path();
        fs::write(&db_path, b"not a sqlite database").expect("write corrupt db");

        let history = History::load(&profile);
        assert!(history.entries().is_empty());
        assert!(!db_path.exists());
        assert_eq!(
            fs::read(profile.dir().join("history.db.corrupt")).expect("corrupt backup"),
            b"not a sqlite database"
        );
    }
}
