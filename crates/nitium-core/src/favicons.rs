//! Persistent site favicon cache (`favicons.db`, SQLite WAL under the platform cache dir).

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::profile::Profile;
use crate::storage;

const SCHEMA_VERSION: u32 = 1;
const MAX_ENTRIES: usize = 1000;
const TTL_SECS: i64 = 30 * 24 * 60 * 60;
const MAX_DIMENSION: u32 = 64;

/// Decoded RGBA8 favicon bitmap ready to wrap into a UI image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaviconImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Extracts a normalized origin key (`scheme://host[:port]`) for `http`/`https` URLs.
pub fn origin_key(raw_url: &str) -> Option<String> {
    let (scheme, rest) = raw_url.split_once("://")?;
    let scheme_lc = scheme.to_ascii_lowercase();
    if scheme_lc != "http" && scheme_lc != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    if host_port.is_empty() {
        return None;
    }
    Some(format!("{scheme_lc}://{}", host_port.to_ascii_lowercase()))
}

/// Disk-backed favicon cache stored in `<cache_dir>/favicons.db`.
pub struct FaviconCache {
    conn: Option<Connection>,
}

impl Default for FaviconCache {
    fn default() -> Self {
        Self { conn: None }
    }
}

impl FaviconCache {
    /// Opens `<cache_dir>/favicons.db`, moving aside any corrupt file and falling back to
    /// an inert cache if the directory cannot be created.
    pub fn open(profile: &Profile) -> Self {
        let path = profile.favicons_path();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(err) = fs::create_dir_all(parent)
        {
            eprintln!(
                "nitium-core: cannot create cache dir {}: {err}",
                parent.display()
            );
            return Self::default();
        }

        match open_and_init(&path) {
            Ok(conn) => Self { conn: Some(conn) },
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
                Self {
                    conn: open_and_init(&path).ok(),
                }
            }
        }
    }

    /// Returns a cached favicon for `origin` if present and within the 30-day TTL.
    pub fn get(&self, origin: &str) -> Option<FaviconImage> {
        let conn = self.conn.as_ref()?;
        let row: Option<(i64, i64, Vec<u8>, i64)> = conn
            .query_row(
                "SELECT width, height, rgba, updated_at FROM favicons WHERE origin = ?1",
                params![origin],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .ok()
            .flatten();

        let (w, h, rgba, updated_at) = row?;
        if now_unix_secs().saturating_sub(updated_at) > TTL_SECS {
            return None;
        }
        let width = u32::try_from(w).ok()?;
        let height = u32::try_from(h).ok()?;
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION || rgba.len() != expected {
            return None;
        }
        Some(FaviconImage {
            width,
            height,
            rgba,
        })
    }

    /// Stores a favicon bitmap for `origin`, evicting the oldest entries past [`MAX_ENTRIES`].
    pub fn put(&self, origin: &str, width: u32, height: u32, rgba: &[u8]) {
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        let Some(expected) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return;
        };
        if width == 0
            || height == 0
            || width > MAX_DIMENSION
            || height > MAX_DIMENSION
            || rgba.len() != expected
        {
            return;
        }
        let now = now_unix_secs();
        let _ = conn.execute(
            "INSERT INTO favicons (origin, width, height, rgba, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(origin) DO UPDATE SET
               width = excluded.width,
               height = excluded.height,
               rgba = excluded.rgba,
               updated_at = excluded.updated_at",
            params![origin, width as i64, height as i64, rgba, now],
        );
        let _ = conn.execute(
            "DELETE FROM favicons
             WHERE origin IN (
               SELECT origin FROM favicons
               ORDER BY updated_at DESC
               LIMIT -1 OFFSET ?1
             )",
            params![MAX_ENTRIES as i64],
        );
    }

    /// Removes all cached favicons.
    pub fn clear(&self) {
        if let Some(conn) = self.conn.as_ref() {
            let _ = conn.execute("DELETE FROM favicons", []);
        }
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn open_and_init(path: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;",
    )?;
    let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version < SCHEMA_VERSION {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS favicons (
                 origin     TEXT PRIMARY KEY,
                 width      INTEGER NOT NULL,
                 height     INTEGER NOT NULL,
                 rgba       BLOB NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_favicons_updated ON favicons(updated_at);",
        )?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    }
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    #[test]
    fn origin_key_extracts_http_and_https_origins() {
        assert_eq!(
            origin_key("https://GitHub.com/user/repo?a=1#top"),
            Some("https://github.com".to_string())
        );
        assert_eq!(
            origin_key("http://localhost:8080/page"),
            Some("http://localhost:8080".to_string())
        );
        assert_eq!(origin_key("nitium://notes"), None);
        assert_eq!(origin_key("about:blank"), None);
        assert_eq!(origin_key("file:///tmp/a.html"), None);
    }

    #[test]
    fn put_get_reopen_and_clear() {
        let profile = Profile::from_dir(scratch_dir("favicons-roundtrip"));
        let cache = FaviconCache::open(&profile);
        let rgba = vec![255u8; 4 * 4 * 4];
        cache.put("https://example.com", 4, 4, &rgba);

        let got = cache.get("https://example.com").expect("cached favicon");
        assert_eq!(got.width, 4);
        assert_eq!(got.height, 4);
        assert_eq!(got.rgba, rgba);

        // Reopen from disk.
        drop(cache);
        let reopened = FaviconCache::open(&profile);
        assert_eq!(reopened.get("https://example.com").unwrap().rgba, rgba);

        // Clear wipes everything.
        reopened.clear();
        assert!(reopened.get("https://example.com").is_none());
    }

    #[test]
    fn rejects_invalid_dimensions_and_recovers_corrupt_db() {
        let profile = Profile::from_dir(scratch_dir("favicons-corrupt"));
        fs::create_dir_all(profile.cache_dir()).unwrap();
        fs::write(profile.favicons_path(), b"not a sqlite file").unwrap();

        let cache = FaviconCache::open(&profile);
        assert!(profile.cache_dir().join("favicons.db.corrupt").exists());

        // Mismatched byte length is ignored.
        cache.put("https://bad.test", 4, 4, &[0u8; 10]);
        assert!(cache.get("https://bad.test").is_none());

        // Valid write works after recovery.
        cache.put("https://ok.test", 2, 2, &[1u8; 16]);
        assert!(cache.get("https://ok.test").is_some());
    }
}
