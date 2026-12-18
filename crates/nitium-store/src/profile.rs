//! Where the browser keeps its data.

use std::path::{Path, PathBuf};

use directories::ProjectDirs;

/// Environment variable that overrides the profile location (useful for testing and
/// for running several isolated browsers).
pub const PROFILE_DIR_ENV: &str = "NITIUM_PROFILE_DIR";

#[derive(Debug, Clone)]
pub struct Profile {
    dir: PathBuf,
    cache_dir: PathBuf,
}

impl Profile {
    pub fn from_dir(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            cache_dir: dir.clone(),
            dir,
        }
    }

    /// `$NITIUM_PROFILE_DIR`, else the platform data directory (e.g. `~/.local/share/nitium`)
    /// paired with the platform cache directory (e.g. `~/.cache/nitium`).
    pub fn default_location() -> Option<Self> {
        if let Some(dir) = std::env::var_os(PROFILE_DIR_ENV).filter(|d| !d.is_empty()) {
            return Some(Self::from_dir(dir));
        }
        ProjectDirs::from("dev", "origiri", "nitium").map(|dirs| Self {
            dir: dirs.data_dir().to_path_buf(),
            cache_dir: dirs.cache_dir().to_path_buf(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn favicons_path(&self) -> PathBuf {
        self.cache_dir.join("favicons.db")
    }

    pub fn thumbnails_path(&self) -> PathBuf {
        self.cache_dir.join("thumbnails.db")
    }

    pub fn adblock_dir(&self) -> PathBuf {
        self.cache_dir.join("adblock")
    }

    pub fn passwords_dir(&self) -> PathBuf {
        self.cache_dir.join("passwords")
    }

    pub fn settings_path(&self) -> PathBuf {
        self.dir.join("settings.ctmt")
    }

    /// Customizable context menu layouts (`menus.ctmt`, Cotomet format).
    pub fn menus_path(&self) -> PathBuf {
        self.dir.join("menus.ctmt")
    }

    /// The schedule: one Tomet file per day (`days/YYYY-MM-DD.tmt`), the recurring events, and
    /// what ringing has handled. The folder is a Tomet vault of its own, so `tomet check` and
    /// `tomet format` work on it.
    pub fn days_dir(&self) -> PathBuf {
        self.dir.join("days")
    }

    /// One day's events and notes (`days/2026-12-18.tmt`).
    pub fn day_path(&self, date: nitium_schedule::Date) -> PathBuf {
        self.days_dir().join(format!("{date}.tmt"))
    }

    /// The events that repeat on weekdays (`days/recurring.tmt`).
    pub fn recurring_path(&self) -> PathBuf {
        self.days_dir().join("recurring.tmt")
    }

    /// What ringing has handled: when it last checked, and the snoozes (`days/state.ctmt`).
    pub fn ring_state_path(&self) -> PathBuf {
        self.days_dir().join("state.ctmt")
    }

    /// URL-keyed cross-app metadata dictionary (`title`, `note`, `tags`, `added`).
    pub fn pages_path(&self) -> PathBuf {
        self.dir.join("pages.ctmt")
    }

    /// Tomet multi-level bookmark collection hierarchy (`=[]`, `==[]`, `===[]`).
    pub fn bookmarks_tree_path(&self) -> PathBuf {
        self.dir.join("bookmarks.tmt")
    }

    pub fn history_path(&self) -> PathBuf {
        self.dir.join("history.db")
    }

    pub fn downloads_path(&self) -> PathBuf {
        self.dir.join("downloads.db")
    }

    /// Unix socket path used for single-instance IPC (forwarding new window/URL requests).
    pub fn ipc_socket_path(&self) -> PathBuf {
        self.cache_dir.join("nitium-instance.sock")
    }

    pub fn session_path(&self) -> PathBuf {
        self.dir.join("session.db")
    }

    pub fn workspaces_dir(&self) -> PathBuf {
        self.dir.join("workspaces")
    }

    pub fn workspace_path(&self, id: &str) -> PathBuf {
        self.workspaces_dir().join(format!("{id}.tmt"))
    }

    pub fn notes_dir(&self) -> PathBuf {
        self.dir.join("notes")
    }

    pub fn note_path(&self, id: &str) -> PathBuf {
        self.notes_dir().join(format!("{id}.tmt"))
    }

    /// Directory for the web engine's own data (cookies, local storage, cache).
    pub fn engine_dir(&self) -> PathBuf {
        self.dir.join("engine")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_live_under_the_profile_dir() {
        let profile = Profile::from_dir("/data/nitium");
        assert_eq!(profile.settings_path(), Path::new("/data/nitium/settings.ctmt"));
        assert_eq!(profile.pages_path(), Path::new("/data/nitium/pages.ctmt"));
        assert_eq!(
            profile.day_path(nitium_schedule::Date::constant(2026, 12, 18)),
            Path::new("/data/nitium/days/2026-12-18.tmt")
        );
        assert_eq!(
            profile.recurring_path(),
            Path::new("/data/nitium/days/recurring.tmt")
        );
        assert_eq!(
            profile.bookmarks_tree_path(),
            Path::new("/data/nitium/bookmarks.tmt")
        );
        assert_eq!(
            profile.thumbnails_path(),
            Path::new("/data/nitium/thumbnails.db")
        );
        assert_eq!(profile.history_path(), Path::new("/data/nitium/history.db"));
        assert_eq!(profile.session_path(), Path::new("/data/nitium/session.db"));
        assert_eq!(profile.workspaces_dir(), Path::new("/data/nitium/workspaces"));
        assert_eq!(
            profile.workspace_path("dev"),
            Path::new("/data/nitium/workspaces/dev.tmt")
        );
        assert_eq!(profile.engine_dir(), Path::new("/data/nitium/engine"));
    }
}
