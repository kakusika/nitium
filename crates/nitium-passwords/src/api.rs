//! Bitwarden / Vaultwarden HTTP API client (`prelogin`, `connect/token`, `sync`).

use std::collections::HashMap;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::crypto::KdfParams;
use crate::error::PasswordError;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CLIENT_NAME: &str = "browser";
const CLIENT_VERSION: &str = "2025.1.0";

/// Resolved Identity and API endpoint URLs for either Bitwarden cloud or self-hosted Vaultwarden.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Original user-entered base URL (e.g. `https://vault.example.com`).
    pub base_url: String,
    pub identity_url: String,
    pub api_url: String,
}

impl ServerConfig {
    /// Parses and normalizes a server URL.
    ///
    /// - `https://vault.bitwarden.com` -> official US cloud endpoints
    /// - `https://vault.bitwarden.eu` -> official EU cloud endpoints
    /// - Any other URL (e.g. Vaultwarden `https://vault.example.com`) -> `<base>/identity` and `<base>/api`
    pub fn from_url(raw: &str) -> Result<Self, PasswordError> {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(PasswordError::InvalidServerUrl("URL is empty".into()));
        }
        let with_scheme = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("https://{trimmed}")
        };
        let parsed = Url::parse(&with_scheme)
            .map_err(|e| PasswordError::InvalidServerUrl(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(PasswordError::InvalidServerUrl(
                "scheme must be http or https".into(),
            ));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| PasswordError::InvalidServerUrl("missing host".into()))?
            .to_ascii_lowercase();

        let base_url = with_scheme.trim_end_matches('/').to_string();
        if host == "vault.bitwarden.com" || host == "bitwarden.com" {
            Ok(Self {
                base_url: "https://vault.bitwarden.com".into(),
                identity_url: "https://identity.bitwarden.com".into(),
                api_url: "https://api.bitwarden.com".into(),
            })
        } else if host == "vault.bitwarden.eu" || host == "bitwarden.eu" {
            Ok(Self {
                base_url: "https://vault.bitwarden.eu".into(),
                identity_url: "https://identity.bitwarden.eu".into(),
                api_url: "https://api.bitwarden.eu".into(),
            })
        } else {
            Ok(Self {
                identity_url: format!("{base_url}/identity"),
                api_url: format!("{base_url}/api"),
                base_url,
            })
        }
    }
}

/// Supported two-factor authentication providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TwoFactorProvider {
    Authenticator = 0,
    Email = 1,
    YubiKey = 3,
    Other = 99,
}

impl TwoFactorProvider {
    pub fn from_code(code: u32) -> Self {
        match code {
            0 => Self::Authenticator,
            1 => Self::Email,
            3 => Self::YubiKey,
            _ => Self::Other,
        }
    }

    pub fn code(self) -> u32 {
        match self {
            Self::Authenticator => 0,
            Self::Email => 1,
            Self::YubiKey => 3,
            Self::Other => 99,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Authenticator => "Authenticator App (TOTP)",
            Self::Email => "Email",
            Self::YubiKey => "YubiKey",
            Self::Other => "Two-Factor Code",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub protected_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawSyncResponse {
    #[serde(alias = "Profile")]
    pub profile: RawProfile,
    #[serde(default, alias = "Ciphers")]
    pub ciphers: Vec<RawCipher>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawProfile {
    #[serde(alias = "Email")]
    pub email: String,
    #[serde(alias = "Key")]
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawCipher {
    #[serde(alias = "Id")]
    pub id: String,
    #[serde(rename = "type", alias = "Type")]
    pub cipher_type: u32,
    #[serde(default, alias = "OrganizationId")]
    pub organization_id: Option<String>,
    #[serde(default, alias = "DeletedDate")]
    pub deleted_date: Option<String>,
    #[serde(default, alias = "Key")]
    pub key: Option<String>,
    #[serde(default, alias = "Name")]
    pub name: Option<String>,
    #[serde(default, alias = "Login")]
    pub login: Option<RawLogin>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawLogin {
    #[serde(default, alias = "Username")]
    pub username: Option<String>,
    #[serde(default, alias = "Password")]
    pub password: Option<String>,
    #[serde(default, alias = "Totp")]
    pub totp: Option<String>,
    #[serde(default, alias = "Uris")]
    pub uris: Option<Vec<RawUri>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawUri {
    #[serde(default, alias = "Uri")]
    pub uri: Option<String>,
    #[serde(default, rename = "match", alias = "Match")]
    pub match_type: Option<u32>,
}

#[derive(Deserialize)]
struct PreloginJson {
    #[serde(default, alias = "Kdf")]
    kdf: u32,
    #[serde(default = "default_pbkdf2_iterations", alias = "KdfIterations")]
    kdf_iterations: u32,
    #[serde(default, alias = "KdfMemory")]
    kdf_memory: Option<u32>,
    #[serde(default, alias = "KdfParallelism")]
    kdf_parallelism: Option<u32>,
}

fn default_pbkdf2_iterations() -> u32 {
    600_000
}

#[derive(Deserialize)]
struct TokenOkJson {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(alias = "Key")]
    key: String,
}

#[derive(Deserialize)]
struct TokenErrJson {
    #[serde(default)]
    error_description: Option<String>,
    #[serde(default, alias = "ErrorModel")]
    error_model: Option<ErrorModelJson>,
    #[serde(default, alias = "TwoFactorProviders")]
    two_factor_providers: Option<Vec<String>>,
    #[serde(default, alias = "TwoFactorProviders2")]
    two_factor_providers2: Option<HashMap<String, serde_json::Value>>,
}

#[derive(Deserialize)]
struct ErrorModelJson {
    #[serde(default, alias = "Message")]
    message: Option<String>,
}

fn make_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .new_agent()
}

/// Fetches KDF parameters for `email` from `/identity/accounts/prelogin`.
pub fn prelogin(server: &ServerConfig, email: &str) -> Result<KdfParams, PasswordError> {
    let agent = make_agent();
    let url = format!("{}/accounts/prelogin", server.identity_url);
    let body = serde_json::json!({ "email": email.trim().to_lowercase() }).to_string();

    let mut resp = agent
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Bitwarden-Client-Name", CLIENT_NAME)
        .header("Bitwarden-Client-Version", CLIENT_VERSION)
        .send(body)
        .map_err(|e| PasswordError::Network(e.to_string()))?;

    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| PasswordError::Network(e.to_string()))?;

    if !(200..300).contains(&status) {
        return Err(PasswordError::Network(format!(
            "prelogin failed (HTTP {status}): {text}"
        )));
    }

    let parsed: PreloginJson = serde_json::from_str(&text)
        .map_err(|e| PasswordError::Network(format!("invalid prelogin JSON: {e}")))?;

    Ok(KdfParams {
        kdf: parsed.kdf,
        iterations: parsed.kdf_iterations,
        memory_mib: parsed.kdf_memory,
        parallelism: parsed.kdf_parallelism,
    })
}

/// Authenticates against `/identity/connect/token` using the derived master password hash.
pub fn login_token(
    server: &ServerConfig,
    email: &str,
    master_password_hash: &str,
    device_id: &str,
    two_factor: Option<(TwoFactorProvider, &str)>,
) -> Result<TokenResponse, PasswordError> {
    let agent = make_agent();
    let url = format!("{}/connect/token", server.identity_url);
    let email_clean = email.trim().to_lowercase();
    let auth_email = URL_SAFE_NO_PAD.encode(email_clean.as_bytes());

    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "password".into()),
        ("username", email_clean),
        ("password", master_password_hash.into()),
        ("scope", "api offline_access".into()),
        ("client_id", CLIENT_NAME.into()),
        ("deviceType", "8".into()),
        ("deviceIdentifier", device_id.into()),
        ("deviceName", "Nitium".into()),
    ];
    if let Some((provider, code)) = two_factor {
        form.push(("twoFactorToken", code.trim().into()));
        form.push(("twoFactorProvider", provider.code().to_string()));
        form.push(("twoFactorRemember", "0".into()));
    }

    let form_refs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();

    let mut resp = agent
        .post(&url)
        .header("Auth-Email", &auth_email)
        .header("Bitwarden-Client-Name", CLIENT_NAME)
        .header("Bitwarden-Client-Version", CLIENT_VERSION)
        .send_form(form_refs)
        .map_err(|e| PasswordError::Network(e.to_string()))?;

    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| PasswordError::Network(e.to_string()))?;

    if (200..300).contains(&status) {
        let ok: TokenOkJson = serde_json::from_str(&text)
            .map_err(|e| PasswordError::Network(format!("invalid token JSON: {e}")))?;
        return Ok(TokenResponse {
            access_token: ok.access_token,
            refresh_token: ok.refresh_token,
            protected_key: ok.key,
        });
    }

    if let Ok(err_json) = serde_json::from_str::<TokenErrJson>(&text) {
        let mut providers = Vec::new();
        if let Some(map) = err_json.two_factor_providers2 {
            for key in map.keys() {
                if let Ok(code) = key.parse::<u32>() {
                    providers.push(TwoFactorProvider::from_code(code));
                }
            }
        } else if let Some(list) = err_json.two_factor_providers {
            for key in list {
                if let Ok(code) = key.parse::<u32>() {
                    providers.push(TwoFactorProvider::from_code(code));
                }
            }
        }
        if !providers.is_empty() {
            providers.sort_by_key(|p| p.code());
            providers.dedup();
            return Err(PasswordError::TwoFactorRequired { providers });
        }
        let msg = err_json
            .error_model
            .and_then(|m| m.message)
            .or(err_json.error_description)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(PasswordError::Auth(msg));
    }

    Err(PasswordError::Auth(format!("HTTP {status}: {text}")))
}

/// Refreshes an expired access token using `refresh_token`.
pub fn refresh_access_token(
    server: &ServerConfig,
    refresh_token: &str,
) -> Result<(String, Option<String>), PasswordError> {
    let agent = make_agent();
    let url = format!("{}/connect/token", server.identity_url);

    let mut resp = agent
        .post(&url)
        .header("Bitwarden-Client-Name", CLIENT_NAME)
        .header("Bitwarden-Client-Version", CLIENT_VERSION)
        .send_form([
            ("grant_type", "refresh_token"),
            ("client_id", CLIENT_NAME),
            ("refresh_token", refresh_token),
        ])
        .map_err(|e| PasswordError::Network(e.to_string()))?;

    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| PasswordError::Network(e.to_string()))?;

    if !(200..300).contains(&status) {
        return Err(PasswordError::Auth(format!(
            "token refresh failed (HTTP {status})"
        )));
    }
    let ok: TokenOkJson = serde_json::from_str(&text)
        .map_err(|e| PasswordError::Network(format!("invalid refresh JSON: {e}")))?;
    Ok((ok.access_token, ok.refresh_token))
}

/// Downloads the encrypted vault snapshot from `GET /api/sync`.
pub fn sync_vault(
    server: &ServerConfig,
    access_token: &str,
) -> Result<RawSyncResponse, PasswordError> {
    let agent = make_agent();
    let url = format!("{}/sync?excludeDomains=true", server.api_url);

    let mut resp = agent
        .get(&url)
        .header("Authorization", &format!("Bearer {access_token}"))
        .header("Bitwarden-Client-Name", CLIENT_NAME)
        .header("Bitwarden-Client-Version", CLIENT_VERSION)
        .call()
        .map_err(|e| PasswordError::Network(e.to_string()))?;

    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| PasswordError::Network(e.to_string()))?;

    if status == 401 {
        return Err(PasswordError::Auth("access token expired".into()));
    }
    if !(200..300).contains(&status) {
        return Err(PasswordError::Network(format!(
            "sync failed (HTTP {status}): {text}"
        )));
    }

    serde_json::from_str(&text)
        .map_err(|e| PasswordError::Network(format!("invalid sync JSON: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_vaultwarden_and_bitwarden_cloud_urls() {
        let vw = ServerConfig::from_url("https://vault.example.com/").unwrap();
        assert_eq!(vw.base_url, "https://vault.example.com");
        assert_eq!(vw.identity_url, "https://vault.example.com/identity");
        assert_eq!(vw.api_url, "https://vault.example.com/api");

        let us = ServerConfig::from_url("vault.bitwarden.com").unwrap();
        assert_eq!(us.identity_url, "https://identity.bitwarden.com");
        assert_eq!(us.api_url, "https://api.bitwarden.com");

        let eu = ServerConfig::from_url("https://vault.bitwarden.eu").unwrap();
        assert_eq!(eu.identity_url, "https://identity.bitwarden.eu");
        assert_eq!(eu.api_url, "https://api.bitwarden.eu");
    }
}
