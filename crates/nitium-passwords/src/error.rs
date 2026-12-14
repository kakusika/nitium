//! Error types for `nitium-passwords`.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum PasswordError {
    #[error("invalid server URL: {0}")]
    InvalidServerUrl(String),

    #[error("network error: {0}")]
    Network(String),

    #[error("authentication failed: {0}")]
    Auth(String),

    #[error("two-factor authentication required")]
    TwoFactorRequired {
        providers: Vec<crate::TwoFactorProvider>,
    },

    #[error("invalid cipher string: {0}")]
    InvalidCipherString(String),

    #[error("decryption failed (wrong master password or corrupted data)")]
    DecryptionFailed,

    #[error("unsupported KDF type: {0}")]
    UnsupportedKdf(u32),

    #[error("invalid KDF parameters: {0}")]
    InvalidKdfParams(String),

    #[error("vault is locked")]
    Locked,

    #[error("not logged in")]
    NotLoggedIn,

    #[error("invalid TOTP secret: {0}")]
    InvalidTotp(String),

    #[error("storage error: {0}")]
    Storage(String),
}
