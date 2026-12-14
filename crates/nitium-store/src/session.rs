//! Volatile session state (`session.db`, SQLite WAL), scoped by workspace.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use nitium_core::input::{self, is_web_url};
use crate::profile::Profile;
use nitium_settings::Settings;
use crate::storage;

pub const DEFAULT_WORKSPACE_ID: &str = "default";
const SCHEMA_VERSION: u32 = 5;

/// Persisted view state of an open browser window (`open_windows`).
///
/// Under the synced-view model, workspaces own tabs while each window only records
/// which workspace and tab index it is currently displaying (future-ready for panes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedWindowView {
    pub workspace_id: String,
    pub active_tab: usize,
}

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

/// Filters `items` to entries whose URL satisfies [`is_web_url`], remapping `active` to the
/// nearest preceding (or clamped) index in the filtered vector.
pub(crate) fn filter_web_tabs<'a, T, U>(
    items: &'a [T],
    active: usize,
    url_of: impl Fn(&T) -> &str,
    map: impl Fn(&'a T) -> U,
) -> (Vec<U>, usize) {
    let mut kept = Vec::new();
    let mut new_active = None;
    for (index, item) in items.iter().enumerate() {
        if !is_web_url(url_of(item)) {
            continue;
        }
        if index <= active {
            new_active = Some(kept.len());
        }
        kept.push(map(item));
    }
    let active_index = new_active.unwrap_or(0).min(kept.len().saturating_sub(1));
    (kept, active_index)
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
        let (tabs, active) = filter_web_tabs(
            entries,
            active,
            |(url, _)| url.as_str(),
            |(url, title)| SessionTab::new(url.clone(), title.clone()),
        );
        Self {
            workspace_id: DEFAULT_WORKSPACE_ID.to_string(),
            tabs,
            active,
            closed_urls: Vec::new(),
        }
    }

    /// Builds a persistent [`Session`] snapshot from a [`nitium_core::tabs::TabList`] for the
    /// default workspace.
    pub fn from_tab_list(list: &nitium_core::tabs::TabList) -> Self {
        Self::from_tab_list_for(list, DEFAULT_WORKSPACE_ID)
    }

    /// Builds a persistent [`Session`] snapshot from a [`nitium_core::tabs::TabList`] for
    /// `workspace_id`, preserving titles, pinned home URLs, custom titles/notes, active
    /// selection, and recently-closed URLs.
    pub fn from_tab_list_for(list: &nitium_core::tabs::TabList, workspace_id: &str) -> Self {
        let active_raw = list.active_index().unwrap_or(0);
        let (tabs, active) = filter_web_tabs(
            list.entries(),
            active_raw,
            |tab| tab.url.as_str(),
            |tab| SessionTab {
                url: tab.url.clone(),
                title: tab.title.clone(),
                pinned_home_url: tab.pinned_home_url.clone(),
                custom_title: tab.custom_title.clone(),
                note: tab.note.clone(),
            },
        );
        Self {
            workspace_id: workspace_id.to_string(),
            tabs,
            active,
            closed_urls: Vec::new(),
        }
        .with_closed_urls(list.closed_urls().to_vec())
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
                let aside = storage::move_aside_db(&path);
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
    tx.execute(
        "DELETE FROM open_windows WHERE workspace_id = ?1",
        params![workspace_id],
    )
    .map_err(io::Error::other)?;
    tx.commit().map_err(io::Error::other)
}

/// Replaces the persisted list of open window views in `session.db` (`open_windows`).
pub fn save_open_windows(profile: &Profile, windows: &[SavedWindowView]) -> io::Result<()> {
    let path = profile.session_path();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut conn = open_and_init(&path).map_err(io::Error::other)?;
    let tx = conn.transaction().map_err(io::Error::other)?;
    tx.execute("DELETE FROM open_windows", [])
        .map_err(io::Error::other)?;
    for (idx, win) in windows.iter().enumerate() {
        tx.execute(
            "INSERT INTO open_windows (window_index, workspace_id, active_tab)
             VALUES (?1, ?2, ?3)",
            params![idx as i64, win.workspace_id, win.active_tab as i64],
        )
        .map_err(io::Error::other)?;
    }
    tx.commit().map_err(io::Error::other)
}

/// Loads persisted open window views from `session.db` in saved order.
pub fn load_open_windows(profile: &Profile) -> Vec<SavedWindowView> {
    let path = profile.session_path();
    if !path.exists() {
        return Vec::new();
    }
    let Ok(conn) = open_and_init(&path) else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT workspace_id, active_tab
         FROM open_windows
         ORDER BY window_index ASC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok(SavedWindowView {
            workspace_id: row.get(0)?,
            active_tab: row.get::<_, i64>(1)?.max(0) as usize,
        })
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn open_and_init(path: &Path) -> rusqlite::Result<Connection> {
    storage::open_sqlite(path, SCHEMA_VERSION, |tx, version| {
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
                 );

                 CREATE TABLE IF NOT EXISTS open_windows (
                     window_index  INTEGER PRIMARY KEY,
                     workspace_id  TEXT NOT NULL,
                     active_tab    INTEGER NOT NULL DEFAULT 0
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
            if version < 4 {
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS open_windows (
                         window_index  INTEGER PRIMARY KEY,
                         workspace_id  TEXT NOT NULL,
                         active_tab    INTEGER NOT NULL DEFAULT 0
                     );",
                )?;
            }
            if version < 5 {
                tx.execute_batch("DROP TABLE IF EXISTS window_tabs;")?;
            }
        }
        Ok(())
    })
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

    let (kept_tabs, active_index) =
        filter_web_tabs(&session.tabs, session.active, |t| t.url.as_str(), |t| t);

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

/// Tabs and closed-tab history to open when the browser starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupPages {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
    pub closed_urls: Vec<String>,
}

/// Reconciles a persisted [`Session`] against the workspace's declared `.tmt` pinned URLs.
///
/// `.tmt` is the source of truth for which pinned tabs exist and in what order:
/// - Each `home_url` in `pinned_urls` reuses a matching `SessionTab` from `session.tabs`
///   (preserving its runtime URL and title) or creates a fresh pinned entry.
/// - Stale pinned tabs in `session.tabs` whose `pinned_home_url` is no longer in
///   `pinned_urls` are dropped.
/// - Unpinned tabs are preserved in order after all pinned tabs.
/// - `active` tracks whichever tab was active, or defaults to `0` clamped to the new list.
pub fn reconcile_workspace_session(session: Session, pinned_urls: &[String]) -> Session {
    let old_active = session.active;
    let mut remaining: Vec<(usize, SessionTab)> = session.tabs.into_iter().enumerate().collect();
    let mut rebuilt = Vec::with_capacity(pinned_urls.len() + remaining.len());
    let mut new_active = None;

    for home_url in pinned_urls {
        if let Some(pos) = remaining
            .iter()
            .position(|(_, tab)| tab.pinned_home_url.as_deref() == Some(home_url.as_str()))
        {
            let (orig_idx, tab) = remaining.remove(pos);
            if orig_idx == old_active {
                new_active = Some(rebuilt.len());
            }
            rebuilt.push(tab);
        } else {
            rebuilt.push(SessionTab::pinned(home_url.clone(), "", home_url.clone()));
        }
    }

    for (orig_idx, tab) in remaining {
        if tab.pinned_home_url.is_none() {
            if orig_idx == old_active {
                new_active = Some(rebuilt.len());
            }
            rebuilt.push(tab);
        }
    }

    let active = new_active.unwrap_or(0).min(rebuilt.len().saturating_sub(1));
    Session {
        workspace_id: session.workspace_id,
        tabs: rebuilt,
        active,
        closed_urls: session.closed_urls,
    }
}

/// Decides what to open at startup: command-line pages, else the reconciled workspace session
/// (with `.tmt` pinned tabs even on a fresh session or when `restore_session` is disabled),
/// else the home page.
pub fn startup_pages(
    cli_args: &[String],
    profile: Option<&Profile>,
    settings: &Settings,
    active_workspace_id: &str,
    pinned_urls: &[String],
) -> StartupPages {
    if !cli_args.is_empty() {
        let tabs = cli_args
            .iter()
            .map(|arg| SessionTab::new(input::resolve(arg, &settings.search_url), ""))
            .collect();
        return StartupPages {
            tabs,
            active: 0,
            closed_urls: Vec::new(),
        };
    }
    let session = if settings.restore_session
        && let Some(profile) = profile
    {
        Session::load_workspace(profile, active_workspace_id)
    } else {
        Session::default().with_workspace(active_workspace_id)
    };
    let reconciled = reconcile_workspace_session(session, pinned_urls);
    if !reconciled.tabs.is_empty() {
        return StartupPages {
            tabs: reconciled.tabs,
            active: reconciled.active,
            closed_urls: reconciled.closed_urls,
        };
    }
    let home = input::resolve(&settings.home_url, &settings.search_url);
    StartupPages {
        tabs: vec![SessionTab::new(home, "")],
        active: 0,
        closed_urls: reconciled.closed_urls,
    }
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

    #[test]
    fn startup_pages_restores_session_tabs_and_closed_urls() {
        let profile = Profile::from_dir(scratch_dir("startup-restore"));
        let saved = Session {
            tabs: vec![
                SessionTab::new("https://a.test/", "Alpha"),
                SessionTab::new("https://b.test/", "Beta"),
            ],
            active: 1,
            closed_urls: vec![
                "https://closed-1.test/".to_string(),
                "https://closed-2.test/".to_string(),
            ],
            ..Session::default()
        };
        saved.save(&profile).expect("save session");

        let settings = Settings {
            restore_session: true,
            ..Settings::default()
        };
        let startup = startup_pages(&[], Some(&profile), &settings, DEFAULT_WORKSPACE_ID, &[]);
        assert_eq!(startup.tabs, saved.tabs);
        assert_eq!(startup.active, 1);
        assert_eq!(startup.closed_urls, saved.closed_urls);

        let mut tab_list = nitium_core::tabs::TabList::new();
        tab_list.restore_closed_urls(startup.closed_urls);
        assert_eq!(
            tab_list.pop_closed_url().as_deref(),
            Some("https://closed-2.test/")
        );
        assert_eq!(
            tab_list.pop_closed_url().as_deref(),
            Some("https://closed-1.test/")
        );
        assert_eq!(tab_list.pop_closed_url(), None);
    }

    #[test]
    fn startup_pages_preserves_closed_urls_when_session_tabs_empty() {
        let profile = Profile::from_dir(scratch_dir("startup-empty-tabs"));
        let saved = Session::from_entries(&[], 0)
            .with_closed_urls(vec!["https://closed.test/".to_string()]);
        saved.save(&profile).expect("save session");

        let settings = Settings {
            restore_session: true,
            home_url: "https://home.test/".to_string(),
            ..Settings::default()
        };
        let startup = startup_pages(&[], Some(&profile), &settings, DEFAULT_WORKSPACE_ID, &[]);
        assert_eq!(startup.tabs, vec![SessionTab::new("https://home.test/", "")]);
        assert_eq!(startup.active, 0);
        assert_eq!(startup.closed_urls, vec!["https://closed.test/".to_string()]);
    }

    #[test]
    fn startup_pages_skips_session_when_disabled_or_cli_args_present() {
        let profile = Profile::from_dir(scratch_dir("startup-disabled"));
        let saved = Session::from_tabs(&["https://saved.test/".to_string()], 0)
            .with_closed_urls(vec!["https://closed.test/".to_string()]);
        saved.save(&profile).expect("save session");

        let disabled = Settings {
            restore_session: false,
            home_url: "https://home.test/".to_string(),
            ..Settings::default()
        };
        let startup_disabled =
            startup_pages(&[], Some(&profile), &disabled, DEFAULT_WORKSPACE_ID, &[]);
        assert_eq!(
            startup_disabled.tabs,
            vec![SessionTab::new("https://home.test/", "")]
        );
        assert!(startup_disabled.closed_urls.is_empty());

        let enabled = Settings {
            restore_session: true,
            ..Settings::default()
        };
        let cli = vec!["https://cli.test/".to_string()];
        let startup_cli = startup_pages(&cli, Some(&profile), &enabled, DEFAULT_WORKSPACE_ID, &[]);
        assert_eq!(
            startup_cli.tabs,
            vec![SessionTab::new("https://cli.test/", "")]
        );
        assert!(startup_cli.closed_urls.is_empty());
    }

    #[test]
    fn reconcile_workspace_session_preserves_runtime_urls_adds_new_and_drops_stale() {
        let session = Session {
            workspace_id: "work".to_string(),
            tabs: vec![
                SessionTab::pinned("https://mail.test/inbox/42", "Inbox (1)", "https://mail.test/"),
                SessionTab::pinned("https://stale.test/page", "Stale", "https://stale.test/"),
                SessionTab::new("https://docs.test/guide", "Guide"),
                SessionTab::new("https://notes.test/", "Notes"),
            ],
            active: 2,
            closed_urls: vec!["https://closed.test/".to_string()],
        };
        let pinned_urls = vec![
            "https://cal.test/".to_string(),
            "https://mail.test/".to_string(),
        ];

        let reconciled = reconcile_workspace_session(session, &pinned_urls);

        assert_eq!(reconciled.workspace_id, "work");
        assert_eq!(reconciled.closed_urls, vec!["https://closed.test/".to_string()]);
        assert_eq!(
            reconciled.tabs,
            vec![
                SessionTab::pinned("https://cal.test/", "", "https://cal.test/"),
                SessionTab::pinned("https://mail.test/inbox/42", "Inbox (1)", "https://mail.test/"),
                SessionTab::new("https://docs.test/guide", "Guide"),
                SessionTab::new("https://notes.test/", "Notes"),
            ]
        );
        assert_eq!(reconciled.active, 2);
    }

    #[test]
    fn reconcile_workspace_session_tracks_reordered_pinned_active_and_clamps_dropped() {
        let session = Session {
            workspace_id: "work".to_string(),
            tabs: vec![
                SessionTab::pinned("https://a.test/sub", "A", "https://a.test/"),
                SessionTab::pinned("https://b.test/sub", "B", "https://b.test/"),
                SessionTab::new("https://c.test/", "C"),
            ],
            active: 0,
            closed_urls: Vec::new(),
        };
        let reordered = reconcile_workspace_session(
            session.clone(),
            &["https://b.test/".to_string(), "https://a.test/".to_string()],
        );
        assert_eq!(reordered.active, 1);
        assert_eq!(reordered.tabs[1].url, "https://a.test/sub");

        // Active stale pinned tab is dropped -> active resets to 0.
        let dropped_active =
            reconcile_workspace_session(session, &["https://b.test/".to_string()]);
        assert_eq!(dropped_active.active, 0);
        assert_eq!(
            dropped_active.tabs,
            vec![
                SessionTab::pinned("https://b.test/sub", "B", "https://b.test/"),
                SessionTab::new("https://c.test/", "C"),
            ]
        );

        // Both empty -> active stays 0 without underflow.
        let empty = reconcile_workspace_session(Session::default(), &[]);
        assert!(empty.tabs.is_empty());
        assert_eq!(empty.active, 0);
    }

    #[test]
    fn startup_pages_opens_tmt_pinned_tabs_even_when_restore_session_disabled() {
        let profile = Profile::from_dir(scratch_dir("startup-tmt-pinned"));
        let saved = Session {
            workspace_id: "work".to_string(),
            tabs: vec![SessionTab::new("https://ephemeral.test/", "Ephemeral")],
            active: 0,
            closed_urls: Vec::new(),
        };
        saved.save(&profile).expect("save session");

        let disabled = Settings {
            restore_session: false,
            home_url: "https://home.test/".to_string(),
            ..Settings::default()
        };
        let pinned = vec!["https://mail.test/".to_string()];
        let startup = startup_pages(&[], Some(&profile), &disabled, "work", &pinned);
        assert_eq!(
            startup.tabs,
            vec![SessionTab::pinned(
                "https://mail.test/",
                "",
                "https://mail.test/"
            )]
        );
        assert_eq!(startup.active, 0);

        let enabled = Settings {
            restore_session: true,
            ..Settings::default()
        };
        let startup_restored = startup_pages(&[], Some(&profile), &enabled, "work", &pinned);
        assert_eq!(
            startup_restored.tabs,
            vec![
                SessionTab::pinned("https://mail.test/", "", "https://mail.test/"),
                SessionTab::new("https://ephemeral.test/", "Ephemeral"),
            ]
        );
        assert_eq!(startup_restored.active, 1);
    }

    #[test]
    fn session_from_tab_list_stores_titles() {
        let mut list = nitium_core::tabs::TabList::new();
        list.push_lazy(1, "https://a.test/", "Page Alpha");
        list.push_lazy(2, "https://b.test/", "Page Beta");
        list.select(2);

        let session = Session::from_tab_list(&list);
        assert_eq!(session.tabs.len(), 2);
        assert_eq!(session.tabs[0].title, "Page Alpha");
        assert_eq!(session.tabs[1].title, "Page Beta");
        assert_eq!(session.active, 1);
    }

    #[test]
    fn session_from_tab_list_and_restore_closed_urls_round_trip() {
        let mut list = nitium_core::tabs::TabList::new();
        list.push(1, "https://open.test/");
        list.push(2, "https://first-closed.test/");
        list.push(3, "https://second-closed.test/");
        list.select(1);

        list.close(2);
        list.close(3);

        let session = Session::from_tab_list(&list);
        assert_eq!(
            session.closed_urls,
            vec![
                "https://first-closed.test/".to_string(),
                "https://second-closed.test/".to_string(),
            ]
        );

        let mut restored = nitium_core::tabs::TabList::new();
        restored.restore_closed_urls(session.closed_urls);
        assert_eq!(
            restored.pop_closed_url().as_deref(),
            Some("https://second-closed.test/")
        );
        assert_eq!(
            restored.pop_closed_url().as_deref(),
            Some("https://first-closed.test/")
        );
        assert_eq!(restored.pop_closed_url(), None);
    }

    #[test]
    fn session_from_tab_list_for_preserves_pinned_home_url_and_workspace_id() {
        let mut list = nitium_core::tabs::TabList::new();
        list.push_lazy_pinned(1, "https://mail.test/inbox", "Mail", "https://mail.test/");
        list.push(2, "about:blank");
        list.push_lazy(3, "https://docs.test/", "Docs");
        list.push(4, "https://closed.test/");
        list.select(3);
        list.close(4);

        let session = Session::from_tab_list_for(&list, "work");
        assert_eq!(session.workspace_id, "work");
        assert_eq!(session.active, 1);
        assert_eq!(
            session.tabs,
            vec![
                SessionTab::pinned("https://mail.test/inbox", "Mail", "https://mail.test/"),
                SessionTab::new("https://docs.test/", "Docs"),
            ]
        );
        assert_eq!(session.closed_urls, vec!["https://closed.test/".to_string()]);
    }

    #[test]
    fn open_windows_round_trip_and_workspace_deletion() {
        let profile = Profile::from_dir(scratch_dir("open-windows-roundtrip"));
        let views = vec![
            SavedWindowView {
                workspace_id: "default".to_string(),
                active_tab: 0,
            },
            SavedWindowView {
                workspace_id: "work".to_string(),
                active_tab: 2,
            },
            SavedWindowView {
                workspace_id: "work".to_string(),
                active_tab: 4,
            },
        ];

        save_open_windows(&profile, &views).unwrap();
        assert_eq!(load_open_windows(&profile), views);

        delete_workspace_state(&profile, "work").unwrap();
        assert_eq!(
            load_open_windows(&profile),
            vec![SavedWindowView {
                workspace_id: "default".to_string(),
                active_tab: 0,
            }]
        );
    }

    #[test]
    fn migrates_v4_schema_dropping_window_tabs_and_preserving_open_windows() {
        let profile = Profile::from_dir(scratch_dir("session-migrate-v4-v5"));
        let path = profile.session_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "PRAGMA user_version = 4;
                 CREATE TABLE workspace_state (
                     workspace_id TEXT PRIMARY KEY,
                     active_index INTEGER NOT NULL DEFAULT 0,
                     last_used_at INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE tabs (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     workspace_id TEXT NOT NULL,
                     position INTEGER NOT NULL,
                     url TEXT NOT NULL,
                     title TEXT NOT NULL DEFAULT '',
                     pinned_home_url TEXT,
                     custom_title TEXT,
                     note TEXT,
                     UNIQUE(workspace_id, position)
                 );
                 CREATE TABLE closed_tabs (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     workspace_id TEXT NOT NULL,
                     position INTEGER NOT NULL,
                     url TEXT NOT NULL,
                     UNIQUE(workspace_id, position)
                 );
                 CREATE TABLE open_windows (
                     window_index INTEGER PRIMARY KEY,
                     workspace_id TEXT NOT NULL,
                     active_tab INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE window_tabs (
                     window_index INTEGER NOT NULL,
                     position INTEGER NOT NULL,
                     url TEXT NOT NULL,
                     title TEXT NOT NULL DEFAULT '',
                     PRIMARY KEY (window_index, position)
                 );
                 INSERT INTO open_windows (window_index, workspace_id, active_tab) VALUES (1, 'work', 2);
                 INSERT INTO window_tabs (window_index, position, url, title) VALUES (1, 0, 'https://example.com/', 'Ex');",
            )
            .unwrap();
        }

        let views = load_open_windows(&profile);
        assert_eq!(
            views,
            vec![SavedWindowView {
                workspace_id: "work".to_string(),
                active_tab: 2,
            }]
        );

        let conn = Connection::open(&path).unwrap();
        let version: u32 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let has_window_tabs: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'window_tabs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!has_window_tabs);
    }
}
