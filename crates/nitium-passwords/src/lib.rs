//! Self-contained Bitwarden / Vaultwarden password manager client for Nitium.
//!
//! Zero dependency on Slint, CEF, or Servo. Keeps decrypted credentials strictly in
//! memory (wiped on lock/drop via `zeroize`), while caching only the encrypted sync
//! snapshot on disk for instant offline unlock.

pub mod api;
pub mod autofill;
pub mod cache;
pub mod crypto;
pub mod error;
pub mod matcher;
pub mod totp;

use std::path::PathBuf;

use zeroize::{Zeroize, ZeroizeOnDrop};

pub use api::{ServerConfig, TwoFactorProvider};
pub use autofill::build_autofill_script;
pub use cache::CachedAccount;
pub use crypto::KdfParams;
pub use error::PasswordError;
pub use matcher::{LoginUri, UriMatchType};
pub use totp::TotpCode;

use api::RawSyncResponse;
use cache::PasswordCache;
use crypto::{SymmetricKey, decrypt_user_key, derive_master_key, derive_master_password_hash, stretch_master_key};

/// A decrypted Bitwarden login item held strictly in memory while unlocked.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct LoginItem {
    pub id: String,
    pub name: String,
    pub username: String,
    pub password: String,
    pub totp_secret: Option<String>,
    #[zeroize(skip)]
    pub uris: Vec<LoginUri>,
}

impl LoginItem {
    pub fn matches_url(&self, page_url: &str) -> bool {
        self.uris.iter().any(|u| matcher::uri_matches(page_url, u))
    }

    pub fn matches_query(&self, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        self.name.to_lowercase().contains(query_lower)
            || self.username.to_lowercase().contains(query_lower)
            || self
                .uris
                .iter()
                .any(|u| u.uri.to_lowercase().contains(query_lower))
    }

    pub fn current_totp(&self) -> Option<TotpCode> {
        let secret = self.totp_secret.as_deref()?;
        totp::generate_now(secret).ok()
    }
}

/// High-level state of the password manager shown to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultStatus {
    LoggedOut,
    Locked {
        server_url: String,
        email: String,
    },
    Unlocked {
        server_url: String,
        email: String,
        item_count: usize,
    },
}

/// Pending 2FA login challenge held in memory until the user enters the code.
#[derive(Zeroize, ZeroizeOnDrop)]
struct PendingLogin {
    #[zeroize(skip)]
    account: CachedAccount,
    master_password_hash: String,
    stretched_key: SymmetricKey,
}

/// Stateful Bitwarden / Vaultwarden client managing authentication, sync, and in-memory secrets.
pub struct PasswordVault {
    cache: Option<PasswordCache>,
    account: Option<CachedAccount>,
    access_token: Option<String>,
    refresh_token: Option<String>,
    user_key: Option<SymmetricKey>,
    items: Vec<LoginItem>,
    pending_2fa: Option<PendingLogin>,
}

impl PasswordVault {
    /// Opens the password vault, loading any previously cached account metadata (locked state).
    pub fn open(cache_dir: Option<PathBuf>) -> Self {
        let cache = cache_dir.map(PasswordCache::new);
        let account = cache.as_ref().and_then(|c| c.load_account());
        Self {
            cache,
            account,
            access_token: None,
            refresh_token: None,
            user_key: None,
            items: Vec::new(),
            pending_2fa: None,
        }
    }

    pub fn status(&self) -> VaultStatus {
        match (&self.account, &self.user_key) {
            (Some(acc), Some(_)) => VaultStatus::Unlocked {
                server_url: acc.server.base_url.clone(),
                email: acc.email.clone(),
                item_count: self.items.len(),
            },
            (Some(acc), None) => VaultStatus::Locked {
                server_url: acc.server.base_url.clone(),
                email: acc.email.clone(),
            },
            (None, _) => VaultStatus::LoggedOut,
        }
    }

    pub fn is_unlocked(&self) -> bool {
        self.user_key.is_some()
    }

    /// Logs into a Vaultwarden / Bitwarden server and performs an initial sync.
    ///
    /// Returns `Err(PasswordError::TwoFactorRequired { providers })` when 2FA is enabled;
    /// follow up with [`Self::submit_two_factor`].
    pub fn login(
        &mut self,
        server_url: &str,
        email: &str,
        master_password: &str,
    ) -> Result<usize, PasswordError> {
        let server = ServerConfig::from_url(server_url)?;
        let email_clean = email.trim().to_lowercase();
        if email_clean.is_empty() || master_password.is_empty() {
            return Err(PasswordError::Auth(
                "email and master password are required".into(),
            ));
        }

        let kdf = api::prelogin(&server, &email_clean)?;
        let master_key = derive_master_key(&email_clean, master_password, &kdf)?;
        let master_password_hash = derive_master_password_hash(&master_key, master_password);
        let stretched_key = stretch_master_key(&master_key)?;

        let device_id = self
            .account
            .as_ref()
            .map(|a| a.device_id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let account = CachedAccount {
            server: server.clone(),
            email: email_clean.clone(),
            device_id: device_id.clone(),
            kdf,
        };

        match api::login_token(&server, &email_clean, &master_password_hash, &device_id, None) {
            Ok(tok) => {
                self.pending_2fa = None;
                self.finish_login(account, stretched_key, tok)
            }
            Err(PasswordError::TwoFactorRequired { providers }) => {
                self.pending_2fa = Some(PendingLogin {
                    account,
                    master_password_hash,
                    stretched_key,
                });
                Err(PasswordError::TwoFactorRequired { providers })
            }
            Err(err) => Err(err),
        }
    }

    /// Completes a 2FA-challenged login with the user's one-time code.
    pub fn submit_two_factor(
        &mut self,
        provider: TwoFactorProvider,
        code: &str,
    ) -> Result<usize, PasswordError> {
        let pending = self
            .pending_2fa
            .as_ref()
            .ok_or(PasswordError::NotLoggedIn)?;
        let tok = api::login_token(
            &pending.account.server,
            &pending.account.email,
            &pending.master_password_hash,
            &pending.account.device_id,
            Some((provider, code)),
        )?;
        let pending = self.pending_2fa.take().ok_or(PasswordError::NotLoggedIn)?;
        self.finish_login(pending.account.clone(), pending.stretched_key.clone(), tok)
    }

    fn finish_login(
        &mut self,
        account: CachedAccount,
        stretched_key: SymmetricKey,
        tok: api::TokenResponse,
    ) -> Result<usize, PasswordError> {
        let user_key = decrypt_user_key(&stretched_key, &tok.protected_key)?;
        let raw_sync = api::sync_vault(&account.server, &tok.access_token)?;
        let items = decrypt_logins(&user_key, &raw_sync);

        if let Some(cache) = self.cache.as_ref() {
            let _ = cache.save_account(&account);
            let _ = cache.save_sync(&raw_sync);
        }

        let count = items.len();
        self.account = Some(account);
        self.access_token = Some(tok.access_token);
        self.refresh_token = tok.refresh_token;
        self.user_key = Some(user_key);
        self.items = items;
        Ok(count)
    }

    /// Unlocks a cached account using only the master password (works offline if cached).
    pub fn unlock(&mut self, master_password: &str) -> Result<usize, PasswordError> {
        let account = self.account.clone().ok_or(PasswordError::NotLoggedIn)?;
        let raw_sync = self
            .cache
            .as_ref()
            .and_then(|c| c.load_sync())
            .ok_or(PasswordError::NotLoggedIn)?;

        let master_key = derive_master_key(&account.email, master_password, &account.kdf)?;
        let stretched_key = stretch_master_key(&master_key)?;
        let user_key = decrypt_user_key(&stretched_key, &raw_sync.profile.key)?;
        let items = decrypt_logins(&user_key, &raw_sync);
        let count = items.len();

        // Try refreshing the token silently if we still have a session or just keep offline unlock.
        self.user_key = Some(user_key);
        self.items = items;
        Ok(count)
    }

    /// Syncs the latest encrypted vault from the server when a session token is active.
    pub fn sync(&mut self) -> Result<usize, PasswordError> {
        let account = self.account.clone().ok_or(PasswordError::NotLoggedIn)?;
        let user_key = self.user_key.clone().ok_or(PasswordError::Locked)?;

        let mut token = self
            .access_token
            .clone()
            .ok_or_else(|| PasswordError::Auth("sign in again to sync with server".into()))?;

        let raw_sync = match api::sync_vault(&account.server, &token) {
            Ok(sync) => sync,
            Err(PasswordError::Auth(_)) if self.refresh_token.is_some() => {
                let rt = self.refresh_token.as_deref().unwrap();
                let (new_access, new_refresh) = api::refresh_access_token(&account.server, rt)?;
                token = new_access.clone();
                self.access_token = Some(new_access);
                if let Some(nr) = new_refresh {
                    self.refresh_token = Some(nr);
                }
                api::sync_vault(&account.server, &token)?
            }
            Err(err) => return Err(err),
        };

        let items = decrypt_logins(&user_key, &raw_sync);
        if let Some(cache) = self.cache.as_ref() {
            let _ = cache.save_sync(&raw_sync);
        }
        let count = items.len();
        self.items = items;
        Ok(count)
    }

    /// Wipes all decrypted credentials and keys from memory, keeping cached account metadata.
    pub fn lock(&mut self) {
        self.user_key = None;
        self.items.clear();
        self.pending_2fa = None;
    }

    /// Locks and deletes all cached account/vault files from disk.
    pub fn logout(&mut self) {
        self.lock();
        self.account = None;
        self.access_token = None;
        self.refresh_token = None;
        if let Some(cache) = self.cache.as_ref() {
            cache.clear();
        }
    }

    /// Returns all unlocked login items matching `page_url`.
    pub fn matching_logins(&self, page_url: &str) -> Vec<&LoginItem> {
        let mut matched: Vec<&LoginItem> = self
            .items
            .iter()
            .filter(|item| item.matches_url(page_url))
            .collect();
        matched.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        matched
    }

    /// Searches all unlocked login items by name, username, or URI.
    pub fn search_logins(&self, query: &str) -> Vec<&LoginItem> {
        let q = query.trim().to_lowercase();
        let mut results: Vec<&LoginItem> = self
            .items
            .iter()
            .filter(|item| item.matches_query(&q))
            .collect();
        results.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        results
    }

    pub fn get_login(&self, id: &str) -> Option<&LoginItem> {
        self.items.iter().find(|item| item.id == id)
    }
}

fn decrypt_logins(user_key: &SymmetricKey, raw: &RawSyncResponse) -> Vec<LoginItem> {
    let mut out = Vec::new();
    for cipher in &raw.ciphers {
        // Type 1 = Login; skip deleted items and org items (Phase 2) cleanly.
        if cipher.cipher_type != 1
            || cipher.deleted_date.is_some()
            || cipher.organization_id.is_some()
        {
            continue;
        }
        let Some(login) = cipher.login.as_ref() else {
            continue;
        };

        // Support both account-key and per-cipher-key encryption.
        let item_key_owned;
        let key: &SymmetricKey = if let Some(enc_item_key) = cipher.key.as_deref() {
            match decrypt_user_key(user_key, enc_item_key) {
                Ok(k) => {
                    item_key_owned = k;
                    &item_key_owned
                }
                Err(_) => continue,
            }
        } else {
            user_key
        };

        let name = cipher
            .name
            .as_deref()
            .and_then(|s| key.decrypt_string(s).ok())
            .unwrap_or_else(|| "(Unnamed)".into());
        let username = login
            .username
            .as_deref()
            .and_then(|s| key.decrypt_string(s).ok())
            .unwrap_or_default();
        let password = login
            .password
            .as_deref()
            .and_then(|s| key.decrypt_string(s).ok())
            .unwrap_or_default();
        let totp_secret = login
            .totp
            .as_deref()
            .and_then(|s| key.decrypt_string(s).ok())
            .filter(|s| !s.trim().is_empty());

        let mut uris = Vec::new();
        if let Some(raw_uris) = login.uris.as_ref() {
            for u in raw_uris {
                if let Some(enc_uri) = u.uri.as_deref()
                    && let Ok(uri) = key.decrypt_string(enc_uri)
                {
                    uris.push(LoginUri {
                        uri,
                        match_type: UriMatchType::from_bitwarden(u.match_type),
                    });
                }
            }
        }

        out.push(LoginItem {
            id: cipher.id.clone(),
            name,
            username,
            password,
            totp_secret,
            uris,
        });
    }
    out
}
