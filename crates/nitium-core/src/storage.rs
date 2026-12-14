//! Small file and SQLite persistence helpers shared by stores.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, Transaction};

/// Writes `text` atomically (temp file + rename) so a crash mid-write cannot leave a
/// truncated file behind.
pub(crate) fn save_text(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = sibling_with_suffix(path, ".tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

/// Moves a corrupt file aside to `<name>.corrupt` so it is never silently overwritten.
pub(crate) fn move_aside_corrupt(path: &Path) -> PathBuf {
    let aside = corrupt_path(path);
    let _ = fs::rename(path, &aside);
    aside
}

/// Moves a corrupt SQLite database and its `-wal` / `-shm` siblings aside.
pub(crate) fn move_aside_db(path: &Path) -> PathBuf {
    let aside = move_aside_corrupt(path);
    for suffix in ["-wal", "-shm"] {
        let sibling = sibling_with_suffix(path, suffix);
        if sibling.exists() {
            move_aside_corrupt(&sibling);
        }
    }
    aside
}

/// Applies standard WAL/busy-timeout PRAGMAs and runs `migrate` inside a transaction whenever
/// `user_version` differs from `target_version`.
pub(crate) fn configure_sqlite(
    conn: &mut Connection,
    target_version: u32,
    migrate: impl FnOnce(&Transaction<'_>, u32) -> rusqlite::Result<()>,
) -> rusqlite::Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != target_version {
        let tx = conn.transaction()?;
        migrate(&tx, version)?;
        tx.pragma_update(None, "user_version", target_version)?;
        tx.commit()?;
    }
    Ok(())
}

/// Opens a SQLite database at `path` and configures its PRAGMAs and schema version.
pub(crate) fn open_sqlite(
    path: &Path,
    target_version: u32,
    migrate: impl FnOnce(&Transaction<'_>, u32) -> rusqlite::Result<()>,
) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    configure_sqlite(&mut conn, target_version, migrate)?;
    Ok(conn)
}

fn corrupt_path(path: &Path) -> PathBuf {
    sibling_with_suffix(path, ".corrupt")
}

pub(crate) fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

#[cfg(test)]
pub(crate) mod test_util {
    use std::path::PathBuf;

    /// A fresh, empty directory unique to this test process and `name`.
    pub fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nitium-core-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::scratch_dir;
    use super::*;

    #[test]
    fn save_text_creates_parents_and_cleans_up_temp_file() {
        let dir = scratch_dir("storage-save-text");
        let path = dir.join("nested/deeper/sample.ctmt");
        save_text(&path, "hello: world\n").expect("save");
        assert_eq!(fs::read_to_string(&path).expect("read"), "hello: world\n");
        assert!(!sibling_with_suffix(&path, ".tmp").exists());
    }

    #[test]
    fn move_aside_corrupt_renames_file() {
        let dir = scratch_dir("storage-corrupt");
        let path = dir.join("sample.ctmt");
        fs::write(&path, "corrupt content").expect("write");
        let aside = move_aside_corrupt(&path);
        assert_eq!(aside, dir.join("sample.ctmt.corrupt"));
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(&aside).expect("kept"), "corrupt content");
    }
}
