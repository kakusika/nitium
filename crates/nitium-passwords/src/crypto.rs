//! Bitwarden / Vaultwarden cryptographic primitives.
//!
//! Implements the Bitwarden client cryptography specification:
//! - Master key derivation via PBKDF2-HMAC-SHA256 (`kdf = 0`) and Argon2id (`kdf = 1`).
//! - Master password hash for `/identity/connect/token`.
//! - HKDF-SHA256 key stretching (`enc` / `mac`).
//! - CipherString Type 0 (`AesCbc256_B64`) and Type 2 (`AesCbc256_HmacSha256_B64`) decryption.

use aes::Aes256;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockDecryptMut, KeyIvInit};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::PasswordError;

type Aes256CbcDec = cbc::Decryptor<Aes256>;
type HmacSha256 = Hmac<Sha256>;

/// Key derivation parameters returned by `/identity/accounts/prelogin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    /// `0` = PBKDF2-SHA256, `1` = Argon2id.
    pub kdf: u32,
    pub iterations: u32,
    /// Memory in MiB (Argon2id only).
    pub memory_mib: Option<u32>,
    /// Parallelism degree (Argon2id only).
    pub parallelism: Option<u32>,
}

/// A 64-byte Bitwarden symmetric key (`enc_key` || `mac_key`).
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SymmetricKey {
    enc_key: [u8; 32],
    mac_key: Option<[u8; 32]>,
}

impl SymmetricKey {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PasswordError> {
        match bytes.len() {
            64 => {
                let mut enc_key = [0u8; 32];
                let mut mac_key = [0u8; 32];
                enc_key.copy_from_slice(&bytes[..32]);
                mac_key.copy_from_slice(&bytes[32..64]);
                Ok(Self {
                    enc_key,
                    mac_key: Some(mac_key),
                })
            }
            32 => {
                let mut enc_key = [0u8; 32];
                enc_key.copy_from_slice(bytes);
                Ok(Self {
                    enc_key,
                    mac_key: None,
                })
            }
            _ => Err(PasswordError::DecryptionFailed),
        }
    }

    /// Decrypts a Bitwarden CipherString (`2.<iv>|<ct>|<mac>` or `0.<iv>|<ct>`) to raw bytes.
    pub fn decrypt_bytes(&self, cipher_string: &str) -> Result<Zeroizing<Vec<u8>>, PasswordError> {
        let (kind_str, rest) = cipher_string
            .split_once('.')
            .ok_or_else(|| PasswordError::InvalidCipherString("missing type prefix".into()))?;
        let kind: u8 = kind_str
            .parse()
            .map_err(|_| PasswordError::InvalidCipherString("invalid type prefix".into()))?;

        let parts: Vec<&str> = rest.split('|').collect();
        match kind {
            0 => {
                if parts.len() != 2 {
                    return Err(PasswordError::InvalidCipherString(
                        "type 0 expects iv|ct".into(),
                    ));
                }
                let iv = BASE64
                    .decode(parts[0])
                    .map_err(|_| PasswordError::InvalidCipherString("bad iv base64".into()))?;
                let mut ct = BASE64
                    .decode(parts[1])
                    .map_err(|_| PasswordError::InvalidCipherString("bad ct base64".into()))?;
                decrypt_aes_cbc(&self.enc_key, &iv, &mut ct)
            }
            2 => {
                if parts.len() != 3 {
                    return Err(PasswordError::InvalidCipherString(
                        "type 2 expects iv|ct|mac".into(),
                    ));
                }
                let mac_key = self.mac_key.as_ref().ok_or(PasswordError::DecryptionFailed)?;
                let iv = BASE64
                    .decode(parts[0])
                    .map_err(|_| PasswordError::InvalidCipherString("bad iv base64".into()))?;
                let mut ct = BASE64
                    .decode(parts[1])
                    .map_err(|_| PasswordError::InvalidCipherString("bad ct base64".into()))?;
                let expected_mac = BASE64
                    .decode(parts[2])
                    .map_err(|_| PasswordError::InvalidCipherString("bad mac base64".into()))?;

                let mut mac = <HmacSha256 as Mac>::new_from_slice(mac_key)
                    .map_err(|_| PasswordError::DecryptionFailed)?;
                mac.update(&iv);
                mac.update(&ct);
                mac.verify_slice(&expected_mac)
                    .map_err(|_| PasswordError::DecryptionFailed)?;

                decrypt_aes_cbc(&self.enc_key, &iv, &mut ct)
            }
            _ => Err(PasswordError::InvalidCipherString(format!(
                "unsupported cipher type {kind}"
            ))),
        }
    }

    /// Decrypts a Bitwarden CipherString to a UTF-8 string.
    pub fn decrypt_string(&self, cipher_string: &str) -> Result<String, PasswordError> {
        let plain = self.decrypt_bytes(cipher_string)?;
        String::from_utf8(plain.to_vec()).map_err(|_| PasswordError::DecryptionFailed)
    }
}

fn decrypt_aes_cbc(
    enc_key: &[u8; 32],
    iv: &[u8],
    ct: &mut [u8],
) -> Result<Zeroizing<Vec<u8>>, PasswordError> {
    if iv.len() != 16 || ct.is_empty() || ct.len() % 16 != 0 {
        return Err(PasswordError::DecryptionFailed);
    }
    let dec = Aes256CbcDec::new_from_slices(enc_key, iv)
        .map_err(|_| PasswordError::DecryptionFailed)?;
    let plain = dec
        .decrypt_padded_mut::<Pkcs7>(ct)
        .map_err(|_| PasswordError::DecryptionFailed)?;
    Ok(Zeroizing::new(plain.to_vec()))
}

/// Derives the 32-byte master key from `email`, `master_password`, and KDF parameters.
pub fn derive_master_key(
    email: &str,
    master_password: &str,
    params: &KdfParams,
) -> Result<Zeroizing<[u8; 32]>, PasswordError> {
    let salt_email = email.trim().to_lowercase();
    let mut key = Zeroizing::new([0u8; 32]);

    match params.kdf {
        0 => {
            if params.iterations == 0 {
                return Err(PasswordError::InvalidKdfParams(
                    "PBKDF2 iterations must be > 0".into(),
                ));
            }
            pbkdf2_hmac::<Sha256>(
                master_password.as_bytes(),
                salt_email.as_bytes(),
                params.iterations,
                key.as_mut(),
            );
            Ok(key)
        }
        1 => {
            let mem_mib = params.memory_mib.unwrap_or(64);
            let parallelism = params.parallelism.unwrap_or(4);
            let m_cost = mem_mib
                .checked_mul(1024)
                .ok_or_else(|| PasswordError::InvalidKdfParams("memory overflow".into()))?;
            let argon_params = Params::new(m_cost, params.iterations, parallelism, Some(32))
                .map_err(|e| PasswordError::InvalidKdfParams(e.to_string()))?;
            let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon_params);
            let salt_hash = Sha256::digest(salt_email.as_bytes());
            argon2
                .hash_password_into(master_password.as_bytes(), &salt_hash, key.as_mut())
                .map_err(|e| PasswordError::InvalidKdfParams(e.to_string()))?;
            Ok(key)
        }
        other => Err(PasswordError::UnsupportedKdf(other)),
    }
}

/// Computes the base64-encoded master password hash sent to `/identity/connect/token`.
pub fn derive_master_password_hash(master_key: &[u8; 32], master_password: &str) -> String {
    let mut hash = Zeroizing::new([0u8; 32]);
    pbkdf2_hmac::<Sha256>(master_key, master_password.as_bytes(), 1, hash.as_mut());
    BASE64.encode(hash.as_ref())
}

/// Stretches the 32-byte master key into a 64-byte `SymmetricKey` via HKDF-Expand (SHA-256).
pub fn stretch_master_key(master_key: &[u8; 32]) -> Result<SymmetricKey, PasswordError> {
    let hkdf = Hkdf::<Sha256>::from_prk(master_key)
        .map_err(|_| PasswordError::DecryptionFailed)?;
    let mut enc_key = [0u8; 32];
    let mut mac_key = [0u8; 32];
    hkdf.expand(b"enc", &mut enc_key)
        .map_err(|_| PasswordError::DecryptionFailed)?;
    hkdf.expand(b"mac", &mut mac_key)
        .map_err(|_| PasswordError::DecryptionFailed)?;
    Ok(SymmetricKey {
        enc_key,
        mac_key: Some(mac_key),
    })
}

/// Decrypts the user's protected symmetric key (`profile.key`) using the stretched master key.
pub fn decrypt_user_key(
    stretched_master_key: &SymmetricKey,
    protected_key: &str,
) -> Result<SymmetricKey, PasswordError> {
    let raw = stretched_master_key.decrypt_bytes(protected_key)?;
    SymmetricKey::from_bytes(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncryptMut;

    type Aes256CbcEnc = cbc::Encryptor<Aes256>;

    fn encrypt_type2(key: &SymmetricKey, plaintext: &[u8]) -> String {
        let iv = [0x11u8; 16];
        let mut buf = vec![0u8; plaintext.len() + 16];
        buf[..plaintext.len()].copy_from_slice(plaintext);
        let ct = Aes256CbcEnc::new_from_slices(&key.enc_key, &iv)
            .unwrap()
            .encrypt_padded_mut::<Pkcs7>(&mut buf, plaintext.len())
            .unwrap()
            .to_vec();
        let mut mac = <HmacSha256 as Mac>::new_from_slice(key.mac_key.as_ref().unwrap()).unwrap();
        mac.update(&iv);
        mac.update(&ct);
        let tag = mac.finalize().into_bytes();
        format!(
            "2.{}|{}|{}",
            BASE64.encode(iv),
            BASE64.encode(ct),
            BASE64.encode(tag)
        )
    }

    #[test]
    fn pbkdf2_and_hkdf_round_trip_decryption() {
        let params = KdfParams {
            kdf: 0,
            iterations: 1000,
            memory_mib: None,
            parallelism: None,
        };
        let master_key = derive_master_key("User@Example.COM", "correct horse", &params).unwrap();
        let hash = derive_master_password_hash(&master_key, "correct horse");
        assert_eq!(BASE64.decode(&hash).unwrap().len(), 32);

        let stretched = stretch_master_key(&master_key).unwrap();
        let user_raw = [0x42u8; 64];
        let protected = encrypt_type2(&stretched, &user_raw);
        let user_key = decrypt_user_key(&stretched, &protected).unwrap();

        let secret = encrypt_type2(&user_key, b"s3cr3t-passw0rd");
        assert_eq!(user_key.decrypt_string(&secret).unwrap(), "s3cr3t-passw0rd");

        // Wrong password fails MAC verification.
        let bad_key = derive_master_key("user@example.com", "wrong", &params).unwrap();
        let bad_stretched = stretch_master_key(&bad_key).unwrap();
        assert!(decrypt_user_key(&bad_stretched, &protected).is_err());
    }

    #[test]
    fn argon2id_master_key_derivation_works() {
        let params = KdfParams {
            kdf: 1,
            iterations: 2,
            memory_mib: Some(16),
            parallelism: Some(1),
        };
        let k1 = derive_master_key("alice@example.com", "pw", &params).unwrap();
        let k2 = derive_master_key("  ALICE@example.com ", "pw", &params).unwrap();
        assert_eq!(k1.as_ref(), k2.as_ref());
    }
}
