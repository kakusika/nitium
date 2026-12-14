//! Volatile session state (`session.db`, SQLite WAL), scoped by workspace.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::input::is_web_url;
use crate::profile::Profile;
use crate::storage;

pub const DEFAULT_WORKSPACE_ID: &str = "default";
const SCHEMA_VERSION: u32 = 3;

/// A single saved tab with its URL, document title, optional pinned home URL,
/// and optional workspace-scoped custom title and note.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SessionTab {
    pub url: String,
    pub title: String,
    /// Home URL for pinned tabs (defined by workspace); `None` for ephemeral tabs.
    pub pinned_home_url: Option<String>,
    pub custom_title: Option<String>,
    pub note: Option<String>,
}

impl SessionTab {
    pub fn new(url: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            title: title.into(),
            pinned_home_url: None,
            custom_title: None,
            note: None,
        }
    }

    pub fn pinned(
        url: impl Into<String>,
        title: impl Into<String>,
        home_url: impl Into<String>,
    ) -> Self {
        Self {
            url: url.into(),
            title: title.into(),
            pinned_home_url: Some(home_url.into()),
            custom_title: None,
            note: None,
        }
    }

    pub fn with_meta(mut self, custom_title: Option<String>, note: Option<String>) -> Self {
        self.custom_title = custom_title;
        self.note = note;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub workspace_id: String,
    pub tabs: Vec<SessionTab>,
    /// Index into `tabs` of the tab that was in front.
    pub active: usize,
    /// Recently closed web URLs in LIFO stack order (last element = most recently closed).
    pub closed_urls: Vec<String>,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            workspace_id: DEFAULT_WORKSPACE_ID.to_string(),
            tabs: Vec::new(),
            active: 0,
            closed_urls: Vec::new(),
        }
    }
}

impl Session {
    /// Builds a session from URLs alone.
    pub fn from_tabs(urls: &[String], active: usize) -> Self {
        let entries: Vec<(String, String)> =
            urls.iter().map(|u| (u.clone(), String::new())).collect();
        Self::from_entries(&entries, active)
    }

    /// Builds a session from `(url, title)` pairs, keeping only real pages.
    pub fn from_entries(entries: &[(String, String)], active: usize) -> Self {
        let mut kept = Vec::new();
        let mut new_active = None;
        for (index, (url, title)) in entries.iter().enumerate() {
            if !is_web_url(url) {
                continue;
            }
            if index <= active {
                new_active = Some(kept.len());
            }
            kept.push(SessionTab::new(url.clone(), title.clone()));
        }
        let active = new_active.unwrap_or(0).min(kept.len().saturating_sub(1));
        Self {
            workspace_id: DEFAULT_WORKSPACE_ID.to_string(),
            tabs: kept,
            active,
            closed_urls: Vec::new(),
        }
    }

    pub fn with_workspace(mut self, workspace_id: impl Into<String>) -> Self {
        self.workspace_id = workspace_id.into();
        self
    }

    pub fn with_closed_urls(mut self, closed_urls: Vec<String>) -> Self {
        self.closed_urls = closed_urls.into_iter().filter(|u| is_web_url(u)).collect();
        self
    }

    pub fn urls(&self) -> Vec<String> {
        self.tabs.iter().map(|t| t.url.clone()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn load(profile: &Profile) -> Self {
        Self::load_workspace(profile, DEFAULT_WORKSPACE_ID)
    }

    pub fn load_workspace(profile: &Profile, workspace_id: &str) -> Self {
        let path = profile.session_path();
        if !path.exists() {
            return Self::default().with_workspace(workspace_id);
        }

        match load_from_db(&path, workspace_id) {
            Ok(session) => session,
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
                Self::default().with_workspace(workspace_id)
            }
        }
    }

    pub fn save(&self, profile: &Profile) -> io::Result<()> {
        let path = profile.session_path();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        save_to_db(&path, self).map_err(io::Error::other)
    }
}

/// Records `workspace_id` as the most recently used workspace in `session.db`
/// and returns its new monotonic millisecond timestamp.
pub fn touch_workspace_used(profile: &Profile, workspace_id: &str) -> io::Result<i64> {
    let path = profile.session_path();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let conn = open_and_init(&path).map_err(io::Error::other)?;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let max_prev: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(last_used_at), 0) FROM workspace_state",
            [],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    let ts = now_ms.max(max_prev.saturating_add(1));
    conn.execute(
        "INSERT INTO workspace_state (workspace_id, active_index, last_used_at)
         VALUES (?1, 0, ?2)
         ON CONFLICT(workspace_id) DO UPDATE SET last_used_at = excluded.last_used_at",
        params![workspace_id, ts],
    )
    .map_err(io::Error::other)?;
    Ok(ts)
}

/// Loads `(workspace_id -> last_used_at)` timestamps from `session.db`.
pub fn load_workspace_last_used(profile: &Profile) -> HashMap<String, i64> {
    let path = profile.session_path();
    if !path.exists() {
        return HashMap::new();
    }
    let Ok(conn) = open_and_init(&path) else {
        return HashMap::new();
    };
    let Ok(mut stmt) = conn.prepare("SELECT workspace_id, last_used_at FROM workspace_state")
    else {
        return HashMap::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    }) else {
        return HashMap::new();
    };
    rows.flatten().collect()
}

/// Removes persisted session rows belonging to a deleted workspace.
pub fn delete_workspace_state(profile: &Profile, workspace_id: &str) -> io::Result<()> {
    let path = profile.session_path();
    if !path.exists() {
        return Ok(());
    }
    let mut conn = open_and_init(&path).map_err(io::Error::other)?;
    let tx = conn.transaction().map_err(io::Error::other)?;
    tx.execute(
        "DELETE FROM workspace_state WHERE workspace_id = ?1",
        params![workspace_id],
    )
    .map_err(io::Error::other)?;
    tx.execute(
        "DELETE FROM tabs WHERE workspace_id = ?1",
        params![workspace_id],
    )
    .map_err(io::Error::other)?;
    tx.execute(
        "DELETE FROM closed_tabs WHERE workspace_id = ?1",
        params![workspace_id],
    )
    .map_err(io::Error::other)?;
    tx.commit().map_err(io::Error::other)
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
        if version == 0 {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS workspace_state (
                     workspace_id  TEXT PRIMARY KEY,
                     active_index  INTEGER NOT NULL DEFAULT 0,
                     last_used_at  INTEGER NOT NULL DEFAULT 0
                 );

                 CREATE TABLE IF NOT EXISTS tabs (
                     id               INTEGER PRIMARY KEY AUTOINCREMENT,
                     workspace_id     TEXT NOT NULL,
                     position         INTEGER NOT NULL,
                     url              TEXT NOT NULL,
                     title            TEXT NOT NULL DEFAULT '',
                     pinned_home_url  TEXT,
                     custom_title     TEXT,
                     note             TEXT,
                     UNIQUE(workspace_id, position)
                 );

                 CREATE TABLE IF NOT EXISTS closed_tabs (
                     id            INTEGER PRIMARY KEY AUTOINCREMENT,
                     workspace_id  TEXT NOT NULL,
                     position      INTEGER NOT NULL,
                     url           TEXT NOT NULL,
                     UNIQUE(workspace_id, position)
                 );",
            )?;
        } else {
            if version < 2 {
                tx.execute_batch(
                    "ALTER TABLE workspace_state ADD COLUMN last_used_at INTEGER NOT NULL DEFAULT 0;",
                )?;
            }
            if version < 3 {
                tx.execute_batch(
                    "ALTER TABLE tabs ADD COLUMN custom_title TEXT;
                     ALTER TABLE tabs ADD COLUMN note TEXT;",
                )?;
            }
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    }

    Ok(conn)
}

fn load_from_db(path: &Path, workspace_id: &str) -> rusqlite::Result<Session> {
    let conn = open_and_init(path)?;

    let active_raw: Option<i64> = conn
        .query_row(
            "SELECT active_index FROM workspace_state WHERE workspace_id = ?1",
            params![workspace_id],
            |row| row.get(0),
        )
        .optional()?;

    let mut tabs_stmt = conn.prepare(
        "SELECT url, title, pinned_home_url, custom_title, note
         FROM tabs
         WHERE workspace_id = ?1
         ORDER BY position ASC",
    )?;
    let tabs: Vec<SessionTab> = tabs_stmt
        .query_map(params![workspace_id], |row| {
            Ok(SessionTab {
                url: row.get(0)?,
                title: row.get(1)?,
                pinned_home_url: row.get(2)?,
                custom_title: row.get(3)?,
                note: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|tab| is_web_url(&tab.url))
        .collect();

    let mut closed_stmt = conn.prepare(
        "SELECT url
         FROM closed_tabs
         WHERE workspace_id = ?1
         ORDER BY position ASC",
    )?;
    let closed_urls: Vec<String> = closed_stmt
        .query_map(params![workspace_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|url| is_web_url(url))
        .collect();

    let active = active_raw
        .unwrap_or(0)
        .max(0)
        .try_into()
        .unwrap_or(usize::MAX)
        .min(tabs.len().saturating_sub(1));

    Ok(Session {
        workspace_id: workspace_id.to_string(),
        tabs,
        active,
        closed_urls,
    })
}

fn save_to_db(path: &Path, session: &Session) -> rusqlite::Result<()> {
    let mut conn = open_and_init(path)?;
    let tx = conn.transaction()?;

    tx.execute(
        "DELETE FROM tabs WHERE workspace_id = ?1",
        params![session.workspace_id],
    )?;

    let mut kept_tabs = Vec::new();
    let mut new_active = None;
    for (index, tab) in session.tabs.iter().enumerate() {
        if !is_web_url(&tab.url) {
            continue;
        }
        if index <= session.active {
            new_active = Some(kept_tabs.len());
        }
        kept_tabs.push(tab);
    }
    let active_index = new_active.unwrap_or(0).min(kept_tabs.len().saturating_sub(1));

    {
        let mut insert_tab = tx.prepare(
            "INSERT INTO tabs (workspace_id, position, url, title, pinned_home_url, custom_title, note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for (pos, tab) in kept_tabs.iter().enumerate() {
            insert_tab.execute(params![
                session.workspace_id,
                pos as i64,
                tab.url,
                tab.title,
                tab.pinned_home_url,
                tab.custom_title,
                tab.note,
            ])?;
        }
    }

    tx.execute(
        "INSERT INTO workspace_state (workspace_id, active_index)
         VALUES (?1, ?2)
         ON CONFLICT(workspace_id) DO UPDATE SET active_index = excluded.active_index",
        params![session.workspace_id, active_index as i64],
    )?;

    tx.execute(
        "DELETE FROM closed_tabs WHERE workspace_id = ?1",
        params![session.workspace_id],
    )?;

    {
        let mut insert_closed = tx.prepare(
            "INSERT INTO closed_tabs (workspace_id, position, url)
             VALUES (?1, ?2, ?3)",
        )?;
        for (pos, url) in session
            .closed_urls
            .iter()
            .filter(|u| is_web_url(u))
            .enumerate()
        {
            insert_closed.execute(params![session.workspace_id, pos as i64, url])?;
        }
    }

    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    fn tabs(urls: &[&str]) -> Vec<SessionTab> {
        urls.iter().map(|u| SessionTab::new(*u, "")).collect()
    }

    fn url_strings(urls: &[&str]) -> Vec<String> {
        urls.iter().map(|u| u.to_string()).collect()
    }

    #[test]
    fn keeps_pages_and_the_active_one() {
        let session = Session::from_tabs(&url_strings(&["https://a.test", "https://b.test"]), 1);
        assert_eq!(session.tabs, tabs(&["https://a.test", "https://b.test"]));
        assert_eq!(session.active, 1);
    }

    #[test]
    fn preserves_titles() {
        let entries = vec![
            ("https://a.test".to_string(), "Page A".to_string()),
            ("https://b.test".to_string(), "Page B".to_string()),
        ];
        let session = Session::from_entries(&entries, 1);
        assert_eq!(session.tabs[0].title, "Page A");
        assert_eq!(session.tabs[1].title, "Page B");
        assert_eq!(session.active, 1);
    }

    #[test]
    fn blank_tabs_are_dropped_and_active_follows() {
        let urls = url_strings(&[
            "about:blank",
            "https://a.test",
            "about:blank",
            "https://b.test",
        ]);
        let session = Session::from_tabs(&urls, 3);
        assert_eq!(session.tabs, tabs(&["https://a.test", "https://b.test"]));
        assert_eq!(session.active, 1);
    }

    #[test]
    fn active_blank_tab_falls_back_to_the_previous_page() {
        let urls = url_strings(&["https://a.test", "about:blank", "https://b.test"]);
        let session = Session::from_tabs(&urls, 1);
        assert_eq!(session.active, 0);
    }

    #[test]
    fn all_blank_is_empty() {
        let session = Session::from_tabs(&url_strings(&["about:blank"]), 0);
        assert!(session.is_empty());
        assert_eq!(session.active, 0);
    }

    #[test]
    fn missing_db_returns_default_without_creating_file() {
        let profile = Profile::from_dir(scratch_dir("session-missing"));
        let session = Session::load(&profile);
        assert_eq!(session, Session::default());
        assert!(!profile.session_path().exists());

        let ws_session = Session::load_workspace(&profile, "work");
        assert_eq!(ws_session, Session::default().with_workspace("work"));
        assert!(!profile.session_path().exists());
    }

    #[test]
    fn round_trip_tabs_pinned_active_and_closed_urls() {
        let profile = Profile::from_dir(scratch_dir("session-roundtrip"));
        let session = Session {
            workspace_id: DEFAULT_WORKSPACE_ID.to_string(),
            tabs: vec![
                SessionTab::pinned("https://mail.test/inbox", "Inbox", "https://mail.test/"),
                SessionTab::new("https://a.test", "Alpha"),
                SessionTab::new("https://b.test", "Beta"),
            ],
            active: 2,
            closed_urls: vec![
                "https://closed-first.test".to_string(),
                "https://closed-second.test".to_string(),
            ],
        };
        session.save(&profile).expect("save");
        assert_eq!(Session::load(&profile), session);
    }

    #[test]
    fn verifies_wal_journal_mode_and_user_version() {
        let profile = Profile::from_dir(scratch_dir("session-pragmas"));
        let session = Session::from_tabs(&url_strings(&["https://a.test"]), 0);
        session.save(&profile).expect("save");

        let conn = Connection::open(profile.session_path()).expect("open");
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .expect("journal_mode");
        let version: u32 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("user_version");

        assert_eq!(mode.to_lowercase(), "wal");
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn multiple_workspaces_coexist_without_clobbering() {
        let profile = Profile::from_dir(scratch_dir("session-workspaces"));
        let ws_a = Session::from_entries(
            &[
                ("https://a1.test".to_string(), "A1".to_string()),
                ("https://a2.test".to_string(), "A2".to_string()),
            ],
            1,
        )
        .with_workspace("alpha")
        .with_closed_urls(vec!["https://a-closed.test".to_string()]);

        let ws_b = Session::from_entries(
            &[("https://b1.test".to_string(), "B1".to_string())],
            0,
        )
        .with_workspace("beta")
        .with_closed_urls(vec!["https://b-closed.test".to_string()]);

        ws_a.save(&profile).expect("save alpha");
        ws_b.save(&profile).expect("save beta");

        assert_eq!(Session::load_workspace(&profile, "alpha"), ws_a);
        assert_eq!(Session::load_workspace(&profile, "beta"), ws_b);
    }

    #[test]
    fn corrupt_db_is_moved_aside_and_returns_default() {
        let profile = Profile::from_dir(scratch_dir("session-corrupt"));
        let db_path = profile.session_path();
        fs::write(&db_path, b"not a sqlite database").expect("write corrupt db");

        let session = Session::load_workspace(&profile, "custom");
        assert_eq!(session, Session::default().with_workspace("custom"));
        assert!(!db_path.exists());
        assert_eq!(
            fs::read(profile.dir().join("session.db.corrupt")).expect("corrupt backup"),
            b"not a sqlite database"
        );
    }
}
