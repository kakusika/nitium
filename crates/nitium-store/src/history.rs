//! Browsing history (`history.db`, SQLite WAL) and address bar suggestions.

use std::fs;
use std::path::Path;

use rusqlite::{Connection, params};

use nitium_core::input::{is_web_url, without_fragment};
use crate::profile::Profile;
use crate::storage;

const SCHEMA_VERSION: u32 = 2;

/// Oldest entries are dropped beyond this many pages.
const MAX_ENTRIES: usize = 5000;

const SCHEMA_SQL: &str = "
    DROP TRIGGER IF EXISTS history_ai;
    DROP TRIGGER IF EXISTS history_ad;
    DROP TRIGGER IF EXISTS history_au;
    DROP TABLE IF EXISTS history_fts;
    DROP TABLE IF EXISTS history;

    CREATE TABLE IF NOT EXISTS history (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        url         TEXT NOT NULL UNIQUE,
        title       TEXT NOT NULL DEFAULT '',
        visits      INTEGER NOT NULL DEFAULT 1,
        last_visit  INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_history_last_visit
        ON history (last_visit DESC);

    CREATE VIRTUAL TABLE IF NOT EXISTS history_fts USING fts5(
        url,
        title,
        content='history',
        content_rowid='id',
        tokenize='trigram'
    );
    CREATE TRIGGER IF NOT EXISTS history_ai AFTER INSERT ON history BEGIN
        INSERT INTO history_fts(rowid, url, title) VALUES (new.id, new.url, new.title);
    END;
    CREATE TRIGGER IF NOT EXISTS history_ad AFTER DELETE ON history BEGIN
        INSERT INTO history_fts(history_fts, rowid, url, title) VALUES ('delete', old.id, old.url, old.title);
    END;
    CREATE TRIGGER IF NOT EXISTS history_au AFTER UPDATE ON history BEGIN
        INSERT INTO history_fts(history_fts, rowid, url, title) VALUES ('delete', old.id, old.url, old.title);
        INSERT INTO history_fts(rowid, url, title) VALUES (new.id, new.url, new.title);
    END;
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visits: u32,
    /// Unix seconds.
    pub last_visit: u64,
}

#[derive(Debug)]
pub struct History {
    conn: Connection,
    /// The page recorded last, so redirects and in-page navigation (`#fragment`,
    /// repeated URL notifications) do not inflate the visit count.
    last_recorded: Option<String>,
}

impl Default for History {
    fn default() -> Self {
        let mut conn = Connection::open_in_memory().expect("open in-memory history db");
        configure_and_init(&mut conn).expect("init in-memory history schema");
        Self {
            conn,
            last_recorded: None,
        }
    }
}

impl History {
    /// Opens the profile's `history.db` with WAL mode and FTS5 schema, recovering
    /// from corrupt database files by moving them aside and starting fresh.
    pub fn open(profile: &Profile) -> Self {
        let path = profile.history_path();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(err) = fs::create_dir_all(parent)
        {
            eprintln!(
                "nitium-core: failed to create directory for {} ({err}); using in-memory history",
                path.display()
            );
            return Self::default();
        }

        match open_and_init(&path) {
            Ok(conn) => Self {
                conn,
                last_recorded: None,
            },
            Err(err) => {
                let aside = storage::move_aside_db(&path);
                eprintln!(
                    "nitium-core: {} is corrupt ({err}); moving it to {}",
                    path.display(),
                    aside.display()
                );
                match open_and_init(&path) {
                    Ok(conn) => Self {
                        conn,
                        last_recorded: None,
                    },
                    Err(err2) => {
                        eprintln!(
                            "nitium-core: failed to reopen {} ({err2}); using in-memory history",
                            path.display()
                        );
                        Self::default()
                    }
                }
            }
        }
    }

    /// Returns all recorded entries ordered by insertion order.
    pub fn entries(&self) -> Vec<HistoryEntry> {
        self.query_entries(
            "SELECT url, title, visits, last_visit
             FROM history
             ORDER BY id ASC",
            [],
        )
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

        let now_i64 = i64::try_from(now).unwrap_or(i64::MAX);
        let result = (|| -> rusqlite::Result<()> {
            let tx = self.conn.transaction()?;
            tx.execute(
                "INSERT INTO history (url, title, visits, last_visit)
                 VALUES (?1, '', 1, ?2)
                 ON CONFLICT(url) DO UPDATE SET
                     visits = visits + 1,
                     last_visit = excluded.last_visit",
                params![key, now_i64],
            )?;
            tx.execute(
                "DELETE FROM history
                 WHERE id IN (
                     SELECT id FROM history
                     ORDER BY last_visit DESC, id DESC
                     LIMIT -1 OFFSET ?1
                 )",
                params![MAX_ENTRIES as i64],
            )?;
            tx.commit()
        })();

        if let Err(err) = result {
            eprintln!("nitium-core: failed to record visit for {key}: {err}");
            return;
        }
        self.last_recorded = Some(key.to_string());
    }

    /// Remembers the title of a page the history already knows.
    pub fn set_title(&mut self, url: &str, title: &str) {
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        let key = without_fragment(url);
        if let Err(err) = self.conn.execute(
            "UPDATE history SET title = ?2 WHERE url = ?1",
            params![key, title],
        ) {
            eprintln!("nitium-core: failed to set title for {key}: {err}");
        }
    }

    /// Removes a single page from history by URL. Returns true if removed.
    pub fn remove(&mut self, url: &str) -> bool {
        let key = without_fragment(url);
        match self
            .conn
            .execute("DELETE FROM history WHERE url = ?1", params![key])
        {
            Ok(deleted) => {
                if deleted > 0 && self.last_recorded.as_deref() == Some(key) {
                    self.last_recorded = None;
                }
                deleted > 0
            }
            Err(err) => {
                eprintln!("nitium-core: failed to remove {key}: {err}");
                false
            }
        }
    }

    /// Returns history entries ordered by most recent visit first, up to `limit`.
    pub fn recent(&self, limit: usize) -> Vec<HistoryEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        self.query_entries(
            "SELECT url, title, visits, last_visit
             FROM history
             ORDER BY last_visit DESC, id DESC
             LIMIT ?1",
            params![limit_i64],
        )
    }

    /// Returns the most visited unique-host sites for the Start Page, up to `limit`.
    pub fn top_sites(&self, limit: usize) -> Vec<HistoryEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let fetch = i64::try_from(limit.saturating_mul(5)).unwrap_or(i64::MAX);
        let candidates = self.query_entries(
            "SELECT url, title, visits, last_visit
             FROM history
             ORDER BY visits DESC, last_visit DESC
             LIMIT ?1",
            params![fetch],
        );
        let mut seen_hosts = std::collections::HashSet::new();
        let mut out = Vec::with_capacity(limit);
        for entry in candidates {
            let host = url::Url::parse(&entry.url)
                .ok()
                .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
                .unwrap_or_else(|| entry.url.clone());
            if seen_hosts.insert(host) {
                out.push(entry);
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    /// Deletes all recorded history entries.
    pub fn clear(&mut self) {
        if let Err(err) = self.conn.execute("DELETE FROM history", []) {
            eprintln!("nitium-core: failed to clear history: {err}");
        }
        self.last_recorded = None;
    }

    /// Pages matching every whitespace-separated term of `query` (in the URL or the
    /// title, case-insensitive), best first: sites whose address starts with the
    /// query, then most visited, then most recent.
    pub fn suggest(&self, query: &str, limit: usize) -> Vec<HistoryEntry> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Vec::new();
        }

        let mut fts_terms = Vec::new();
        let mut short_terms = Vec::new();
        for term in trimmed.split_whitespace() {
            if term.chars().count() >= 3 {
                fts_terms.push(escape_fts5_term(term));
            } else {
                short_terms.push(term.to_lowercase());
            }
        }

        let candidates = if !fts_terms.is_empty() {
            let match_expr = fts_terms.join(" AND ");
            self.query_entries(
                "SELECT h.url, h.title, h.visits, h.last_visit
                 FROM history_fts f
                 JOIN history h ON h.id = f.rowid
                 WHERE history_fts MATCH ?1",
                params![match_expr],
            )
        } else if let Some(first) = short_terms.first()
            && first.is_ascii()
        {
            self.query_entries(
                "SELECT url, title, visits, last_visit
                 FROM history
                 WHERE instr(lower(url), ?1) > 0 OR instr(lower(title), ?1) > 0",
                params![first],
            )
        } else {
            self.query_entries(
                "SELECT url, title, visits, last_visit FROM history",
                [],
            )
        };

        let lower_query = trimmed.to_lowercase();
        let mut matches: Vec<(HistoryEntry, bool)> = candidates
            .into_iter()
            .filter_map(|entry| {
                let lower_url = entry.url.to_lowercase();
                let lower_title = entry.title.to_lowercase();
                let matches_short = short_terms
                    .iter()
                    .all(|t| lower_url.contains(t) || lower_title.contains(t));
                matches_short.then(|| {
                    let prefix = address_starts_with(&lower_url, &lower_query);
                    (entry, prefix)
                })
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

    fn query_entries(&self, sql: &str, params: impl rusqlite::Params) -> Vec<HistoryEntry> {
        let result = (|| -> rusqlite::Result<Vec<HistoryEntry>> {
            let mut stmt = self.conn.prepare(sql)?;
            let rows = stmt.query_map(params, row_to_entry)?;
            rows.collect()
        })();
        match result {
            Ok(entries) => entries,
            Err(err) => {
                eprintln!("nitium-core: history query failed: {err}");
                Vec::new()
            }
        }
    }
}

fn escape_fts5_term(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

/// `example.com/x` starts with `exa` once the scheme and a leading `www.` are ignored.
fn address_starts_with(lower_url: &str, lower_query: &str) -> bool {
    let rest = lower_url
        .split_once("://")
        .map_or(lower_url, |(_, rest)| rest);
    rest.strip_prefix("www.").unwrap_or(rest).starts_with(lower_query)
}

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    let visits_raw: i64 = row.get(2)?;
    let last_visit_raw: i64 = row.get(3)?;
    Ok(HistoryEntry {
        url: row.get(0)?,
        title: row.get(1)?,
        visits: visits_raw.clamp(0, u32::MAX as i64) as u32,
        last_visit: last_visit_raw.max(0) as u64,
    })
}

fn open_and_init(path: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    configure_and_init(&mut conn)?;
    Ok(conn)
}

fn configure_and_init(conn: &mut Connection) -> rusqlite::Result<()> {
    storage::configure_sqlite(conn, SCHEMA_VERSION, |tx, _| tx.execute_batch(SCHEMA_SQL))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    fn urls(entries: &[HistoryEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.url.as_str()).collect()
    }

    #[test]
    fn records_and_counts_visits() {
        let mut history = History::default();
        history.record_visit("https://a.test/", 1);
        history.record_visit("https://b.test/", 2);
        history.record_visit("https://a.test/", 3);
        let entries = history.entries();
        assert_eq!(entries.len(), 2);
        let a = &entries[0];
        assert_eq!((a.visits, a.last_visit), (2, 3));
    }

    #[test]
    fn repeated_notifications_and_fragments_count_once() {
        let mut history = History::default();
        history.record_visit("https://a.test/doc", 1);
        history.record_visit("https://a.test/doc", 1);
        history.record_visit("https://a.test/doc#intro", 2);
        let entries = history.entries();
        assert_eq!(entries[0].visits, 1);
        assert_eq!(entries[0].url, "https://a.test/doc");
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
        let entries = history.entries();
        assert_eq!(entries.len(), MAX_ENTRIES);
        // The oldest were dropped.
        assert!(entries.iter().all(|e| e.last_visit >= 10));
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
    fn incremental_persistence_across_reopen() {
        let profile = Profile::from_dir(scratch_dir("history-incremental"));
        let expected = {
            let mut history = History::open(&profile);
            history.record_visit("https://a.test/", 1);
            history.set_title("https://a.test/", "A");
            history.record_visit("https://b.test/", 2);
            history.record_visit("https://a.test/", 3);
            history.entries()
        };

        let reopened = History::open(&profile);
        assert_eq!(reopened.entries(), expected);
        assert_eq!(urls(&reopened.suggest("a.test", 5)), ["https://a.test/"]);
    }

    #[test]
    fn trigram_matches_url_substrings_cjk_and_mixed_terms() {
        let mut history = History::default();
        history.record_visit("https://docs.rs/serde", 1);
        history.set_title("https://docs.rs/serde", "serde - Rust a guide");
        history.record_visit("https://ja.example.org/", 2);
        history.set_title("https://ja.example.org/", "東京のブラウザ案内");

        assert_eq!(urls(&history.suggest("serde", 5)), ["https://docs.rs/serde"]);
        assert_eq!(urls(&history.suggest("rust a", 5)), ["https://docs.rs/serde"]);
        assert_eq!(urls(&history.suggest("ブラウザ", 5)), ["https://ja.example.org/"]);
        assert_eq!(urls(&history.suggest("東京", 5)), ["https://ja.example.org/"]);
        assert_eq!(urls(&history.suggest("東京 ブラウザ", 5)), ["https://ja.example.org/"]);
    }

    #[test]
    fn hostile_fts5_punctuation_does_not_error() {
        let mut history = History::default();
        history.record_visit("https://docs.rs/serde", 1);
        history.set_title("https://docs.rs/serde", "serde");
        assert!(history.suggest("\"OR*NOT-()", 5).is_empty());
        assert!(history.suggest("foo\"bar OR (baz*)", 5).is_empty());
    }

    #[test]
    fn history_fts_stays_in_sync_after_mutations() {
        let mut history = History::default();
        history.record_visit("https://alpha.test/", 1);
        history.set_title("https://alpha.test/", "OldTitle");
        assert_eq!(urls(&history.suggest("OldTitle", 5)), ["https://alpha.test/"]);

        history.set_title("https://alpha.test/", "NewTitle");
        assert!(history.suggest("OldTitle", 5).is_empty());
        assert_eq!(urls(&history.suggest("NewTitle", 5)), ["https://alpha.test/"]);

        assert!(history.remove("https://alpha.test/"));
        assert!(history.suggest("NewTitle", 5).is_empty());

        history.record_visit("https://beta.test/", 2);
        history.set_title("https://beta.test/", "BetaPage");
        assert_eq!(urls(&history.suggest("BetaPage", 5)), ["https://beta.test/"]);

        history.clear();
        assert!(history.suggest("BetaPage", 5).is_empty());
    }

    #[test]
    fn verifies_wal_journal_mode_and_user_version() {
        let profile = Profile::from_dir(scratch_dir("history-pragmas"));
        let mut history = History::open(&profile);
        history.record_visit("https://a.test/", 1);
        drop(history);

        let conn = Connection::open(profile.history_path()).expect("open");
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .expect("journal_mode");
        let version: u32 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("user_version");

        assert_eq!(mode.to_lowercase(), "wal");
        assert_eq!(version, 2);
    }

    #[test]
    fn upgrades_legacy_schema_without_fts() {
        let profile = Profile::from_dir(scratch_dir("history-legacy"));
        {
            let conn = Connection::open(profile.history_path()).expect("open legacy");
            conn.execute_batch(
                "CREATE TABLE history (
                     url TEXT PRIMARY KEY,
                     title TEXT NOT NULL DEFAULT '',
                     visits INTEGER NOT NULL DEFAULT 1,
                     last_visit INTEGER NOT NULL DEFAULT 0
                 );
                 PRAGMA user_version = 1;",
            )
            .expect("create v1");
        }

        let mut history = History::open(&profile);
        history.record_visit("https://fresh.test/", 42);
        history.set_title("https://fresh.test/", "Fresh");
        assert_eq!(urls(&history.suggest("Fresh", 5)), ["https://fresh.test/"]);
    }

    #[test]
    fn corrupt_db_is_moved_aside_and_opens_fresh() {
        let profile = Profile::from_dir(scratch_dir("history-corrupt"));
        let db_path = profile.history_path();
        fs::write(&db_path, b"not a sqlite database").expect("write corrupt db");

        let mut history = History::open(&profile);
        assert!(history.entries().is_empty());
        assert_eq!(
            fs::read(profile.dir().join("history.db.corrupt")).expect("corrupt backup"),
            b"not a sqlite database"
        );

        history.record_visit("https://recovered.test/", 1);
        drop(history);
        assert_eq!(
            urls(&History::open(&profile).entries()),
            ["https://recovered.test/"]
        );
    }
}
