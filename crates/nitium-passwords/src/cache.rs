//! Encrypted on-disk cache for offline unlock and fast startup.
//!
//! Only account metadata and the **encrypted** `/api/sync` response are stored on disk.
//! Decrypted passwords, master keys, and session tokens are never persisted.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::api::{RawSyncResponse, ServerConfig};
use crate::crypto::KdfParams;
use crate::error::PasswordError;

const META_FILE: &str = "account.json";
const SYNC_FILE: &str = "vault.enc.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedAccount {
    pub server: ServerConfig,
    pub email: String,
    pub device_id: String,
    pub kdf: KdfParams,
}

#[derive(Debug, Clone)]
pub struct PasswordCache {
    dir: PathBuf,
}

impl PasswordCache {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn load_account(&self) -> Option<CachedAccount> {
        let bytes = fs::read(self.dir.join(META_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save_account(&self, account: &CachedAccount) -> Result<(), PasswordError> {
        let bytes = serde_json::to_vec_pretty(account)
            .map_err(|e| PasswordError::Storage(e.to_string()))?;
        write_private(&self.dir, META_FILE, &bytes)
    }

    pub fn load_sync(&self) -> Option<RawSyncResponse> {
        let bytes = fs::read(self.dir.join(SYNC_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save_sync(&self, sync: &RawSyncResponse) -> Result<(), PasswordError> {
        let bytes =
            serde_json::to_vec(sync).map_err(|e| PasswordError::Storage(e.to_string()))?;
        write_private(&self.dir, SYNC_FILE, &bytes)
    }

    pub fn clear(&self) {
        let _ = fs::remove_file(self.dir.join(META_FILE));
        let _ = fs::remove_file(self.dir.join(SYNC_FILE));
    }
}

fn write_private(dir: &Path, filename: &str, bytes: &[u8]) -> Result<(), PasswordError> {
    fs::create_dir_all(dir).map_err(|e| PasswordError::Storage(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }

    let tmp = dir.join(format!("{filename}.tmp"));
    let dst = dir.join(filename);
    fs::write(&tmp, bytes).map_err(|e| PasswordError::Storage(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, &dst).map_err(|e| PasswordError::Storage(e.to_string()))?;
    Ok(())
}
