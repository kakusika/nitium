//! SQLite WAL download history store (`downloads.db`).
//!
//! Persists completed, failed, and cancelled downloads so users can search, open files,
//! reveal folders, or clear history across browser sessions.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, params};

use nitium_core::unix_now;

use crate::profile::Profile;
use crate::storage;

const SCHEMA_VERSION: i32 = 1;
const MAX_DOWNLOAD_RECORDS: i64 = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStatus {
    InProgress,
    Paused,
    Completed,
    Cancelled,
    Failed,
}

impl DownloadStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InProgress => "in-progress",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "in-progress" => Self::InProgress,
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            "failed" => Self::Failed,
            _ => Self::Failed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRecord {
    pub id: i64,
    pub url: String,
    pub filename: String,
    pub path: PathBuf,
    pub total_bytes: u64,
    pub received_bytes: u64,
    pub status: DownloadStatus,
    pub error: Option<String>,
    pub started_at: u64,
    pub finished_at: Option<u64>,
}

#[derive(Clone, Default)]
pub struct DownloadsStore {
    conn: Option<Arc<Mutex<Connection>>>,
}

impl DownloadsStore {
    pub fn open(profile: &Profile) -> Self {
        let path = profile.downloads_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match open_db(&path) {
            Ok(conn) => Self {
                conn: Some(Arc::new(Mutex::new(conn))),
            },
            Err(err) => {
                let aside = storage::move_aside_corrupt(&path);
                eprintln!(
                    "nitium-store: {} is corrupt ({err}); moving it to {}",
                    path.display(),
                    aside.display()
                );
                match open_db(&path) {
                    Ok(conn) => Self {
                        conn: Some(Arc::new(Mutex::new(conn))),
                    },
                    Err(err2) => {
                        eprintln!("nitium-store: cannot reopen {}: {err2}", path.display());
                        Self::default()
                    }
                }
            }
        }
    }

    /// Inserts a newly started download and returns its persistent row ID.
    pub fn record_start(
        &self,
        url: &str,
        filename: &str,
        path: &Path,
        total_bytes: Option<u64>,
    ) -> i64 {
        let Some(conn) = self.conn.as_ref() else {
            return 0;
        };
        let guard = conn.lock().unwrap_or_else(|e| e.into_inner());
        let now = unix_now() as i64;
        let path_str = path.to_string_lossy();
        let total = total_bytes.unwrap_or(0) as i64;
        if guard
            .execute(
                "INSERT INTO downloads
                 (url, filename, path, total_bytes, received_bytes, status, error, started_at, finished_at)
                 VALUES (?1, ?2, ?3, ?4, 0, 'in-progress', NULL, ?5, NULL)",
                params![url, filename, path_str.as_ref(), total, now],
            )
            .is_ok()
        {
            let row_id = guard.last_insert_rowid();
            let _ = guard.execute(
                "DELETE FROM downloads WHERE id IN (
                    SELECT id FROM downloads ORDER BY started_at DESC, id DESC LIMIT -1 OFFSET ?1
                )",
                params![MAX_DOWNLOAD_RECORDS],
            );
            row_id
        } else {
            0
        }
    }

    /// Marks a download completed or failed.
    pub fn mark_finished(
        &self,
        row_id: i64,
        path: &Path,
        received_bytes: u64,
        total_bytes: u64,
        error: Option<&str>,
    ) {
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        if row_id <= 0 {
            return;
        }
        let guard = conn.lock().unwrap_or_else(|e| e.into_inner());
        let now = unix_now() as i64;
        let status = if error.is_some() {
            DownloadStatus::Failed
        } else {
            DownloadStatus::Completed
        };
        let path_str = path.to_string_lossy();
        let _ = guard.execute(
            "UPDATE downloads
             SET path = ?2, received_bytes = ?3, total_bytes = ?4, status = ?5, error = ?6, finished_at = ?7
             WHERE id = ?1",
            params![
                row_id,
                path_str.as_ref(),
                received_bytes as i64,
                total_bytes as i64,
                status.as_str(),
                error,
                now
            ],
        );
    }

    /// Marks a download cancelled.
    pub fn mark_cancelled(&self, row_id: i64, received_bytes: u64) {
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        if row_id <= 0 {
            return;
        }
        let guard = conn.lock().unwrap_or_else(|e| e.into_inner());
        let now = unix_now() as i64;
        let _ = guard.execute(
            "UPDATE downloads
             SET received_bytes = ?2, status = 'cancelled', finished_at = ?3
             WHERE id = ?1",
            params![row_id, received_bytes as i64, now],
        );
    }

    /// Deletes a single download record from history (does not delete the file on disk).
    pub fn remove(&self, row_id: i64) {
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        let guard = conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = guard.execute("DELETE FROM downloads WHERE id = ?1", params![row_id]);
    }

    /// Clears all finished/cancelled/failed records from history.
    pub fn clear_finished(&self) {
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        let guard = conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = guard.execute(
            "DELETE FROM downloads WHERE status NOT IN ('in-progress', 'paused')",
            [],
        );
    }

    /// Lists recent download records, optionally filtered by `query` across filename and URL.
    pub fn list(&self, query: &str, limit: usize) -> Vec<DownloadRecord> {
        let Some(conn) = self.conn.as_ref() else {
            return Vec::new();
        };
        let guard = conn.lock().unwrap_or_else(|e| e.into_inner());
        let q = query.trim().to_lowercase();
        let mut out = Vec::new();
        let sql = "SELECT id, url, filename, path, total_bytes, received_bytes, status, error, started_at, finished_at
                   FROM downloads
                   ORDER BY started_at DESC, id DESC
                   LIMIT ?1";
        let Ok(mut stmt) = guard.prepare(sql) else {
            return out;
        };
        let fetch_limit = if q.is_empty() {
            limit as i64
        } else {
            MAX_DOWNLOAD_RECORDS
        };
        let Ok(rows) = stmt.query_map(params![fetch_limit], |row| {
            Ok(DownloadRecord {
                id: row.get(0)?,
                url: row.get(1)?,
                filename: row.get(2)?,
                path: PathBuf::from(row.get::<_, String>(3)?),
                total_bytes: row.get::<_, i64>(4)?.max(0) as u64,
                received_bytes: row.get::<_, i64>(5)?.max(0) as u64,
                status: DownloadStatus::parse(&row.get::<_, String>(6)?),
                error: row.get(7)?,
                started_at: row.get::<_, i64>(8)?.max(0) as u64,
                finished_at: row.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u64),
            })
        }) else {
            return out;
        };
        for rec in rows.flatten() {
            if !q.is_empty()
                && !rec.filename.to_lowercase().contains(&q)
                && !rec.url.to_lowercase().contains(&q)
            {
                continue;
            }
            out.push(rec);
            if out.len() >= limit {
                break;
            }
        }
        out
    }
}

fn open_db(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS downloads (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            url TEXT NOT NULL,
            filename TEXT NOT NULL,
            path TEXT NOT NULL,
            total_bytes INTEGER NOT NULL DEFAULT 0,
            received_bytes INTEGER NOT NULL DEFAULT 0,
            status TEXT NOT NULL,
            error TEXT,
            started_at INTEGER NOT NULL,
            finished_at INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_downloads_started ON downloads(started_at DESC);",
    )?;
    // Any download left in-progress/paused from a crashed previous run becomes interrupted/cancelled.
    conn.execute(
        "UPDATE downloads SET status = 'cancelled' WHERE status IN ('in-progress', 'paused')",
        [],
    )?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    #[test]
    fn record_finish_search_and_clear() {
        let profile = Profile::from_dir(scratch_dir("downloads-store"));
        let store = DownloadsStore::open(&profile);

        let id1 = store.record_start(
            "https://example.com/archive.tar.gz",
            "archive.tar.gz",
            Path::new("/tmp/archive.tar.gz"),
            Some(1024),
        );
        assert!(id1 > 0);
        store.mark_finished(id1, Path::new("/tmp/archive.tar.gz"), 1024, 1024, None);

        let id2 = store.record_start(
            "https://example.com/manual.pdf",
            "manual.pdf",
            Path::new("/tmp/manual.pdf"),
            Some(500),
        );
        store.mark_cancelled(id2, 200);

        let all = store.list("", 50);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].filename, "manual.pdf");
        assert_eq!(all[0].status, DownloadStatus::Cancelled);
        assert_eq!(all[1].filename, "archive.tar.gz");
        assert_eq!(all[1].status, DownloadStatus::Completed);

        let filtered = store.list("archive", 50);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, id1);

        store.remove(id1);
        assert_eq!(store.list("", 50).len(), 1);

        store.clear_finished();
        assert!(store.list("", 50).is_empty());
    }
}
