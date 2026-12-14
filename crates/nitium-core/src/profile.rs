//! Where the browser keeps its data.

use std::path::{Path, PathBuf};

use directories::ProjectDirs;

/// Environment variable that overrides the profile location (useful for testing and
/// for running several isolated browsers).
pub const PROFILE_DIR_ENV: &str = "NITIUM_PROFILE_DIR";

#[derive(Debug, Clone)]
pub struct Profile {
    dir: PathBuf,
}

impl Profile {
    pub fn from_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `$NITIUM_PROFILE_DIR`, else the platform data directory (e.g. `~/.local/share/nitium`).
    pub fn default_location() -> Option<Self> {
        if let Some(dir) = std::env::var_os(PROFILE_DIR_ENV).filter(|d| !d.is_empty()) {
            return Some(Self::from_dir(dir));
        }
        ProjectDirs::from("dev", "origiri", "nitium")
            .map(|dirs| Self::from_dir(dirs.data_dir().to_path_buf()))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn settings_path(&self) -> PathBuf {
        self.dir.join("settings.ctmt")
    }

    pub fn bookmarks_path(&self) -> PathBuf {
        self.dir.join("bookmark.ctmt")
    }

    pub fn history_path(&self) -> PathBuf {
        self.dir.join("history.db")
    }

    pub fn session_path(&self) -> PathBuf {
        self.dir.join("session.db")
    }

    pub fn workspaces_dir(&self) -> PathBuf {
        self.dir.join("workspaces")
    }

    pub fn workspaces_path(&self) -> PathBuf {
        self.dir.join("workspaces.ctmt")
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
        assert_eq!(profile.bookmarks_path(), Path::new("/data/nitium/bookmark.ctmt"));
        assert_eq!(profile.history_path(), Path::new("/data/nitium/history.db"));
        assert_eq!(profile.session_path(), Path::new("/data/nitium/session.db"));
        assert_eq!(profile.workspaces_dir(), Path::new("/data/nitium/workspaces"));
        assert_eq!(
            profile.workspaces_path(),
            Path::new("/data/nitium/workspaces.ctmt")
        );
        assert_eq!(
            profile.workspace_path("dev"),
            Path::new("/data/nitium/workspaces/dev.tmt")
        );
        assert_eq!(profile.engine_dir(), Path::new("/data/nitium/engine"));
    }
}
