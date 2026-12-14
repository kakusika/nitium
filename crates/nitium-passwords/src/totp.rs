//! RFC 6238 TOTP (Time-based One-Time Password) code generator.
//!
//! Supports both `otpauth://totp/...` URIs and raw Base32 secrets as stored by
//! Bitwarden / Vaultwarden login items.

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::{Sha256, Sha512};
use url::Url;

use crate::error::PasswordError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TotpAlgorithm {
    Sha1,
    Sha256,
    Sha512,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TotpCode {
    pub code: String,
    pub seconds_remaining: u64,
    pub period: u64,
}

/// Generates the current TOTP code for a Bitwarden `login.totp` string.
pub fn generate_now(raw: &str) -> Result<TotpCode, PasswordError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| PasswordError::InvalidTotp("system clock before epoch".into()))?
        .as_secs();
    generate_at(raw, now)
}

/// Generates a TOTP code at a specific Unix timestamp (seconds).
pub fn generate_at(raw: &str, unix_secs: u64) -> Result<TotpCode, PasswordError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PasswordError::InvalidTotp("empty TOTP field".into()));
    }

    let (secret_b32, digits, period, algo) = if trimmed.starts_with("otpauth://") {
        parse_otpauth(trimmed)?
    } else {
        (trimmed.to_string(), 6u32, 30u64, TotpAlgorithm::Sha1)
    };

    if period == 0 || !(6..=8).contains(&digits) {
        return Err(PasswordError::InvalidTotp(
            "invalid digits or period".into(),
        ));
    }

    let secret = decode_base32(&secret_b32)?;
    let counter = (unix_secs / period).to_be_bytes();
    let digest = match algo {
        TotpAlgorithm::Sha1 => {
            let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(&secret)
                .map_err(|_| PasswordError::InvalidTotp("hmac init failed".into()))?;
            mac.update(&counter);
            mac.finalize().into_bytes().to_vec()
        }
        TotpAlgorithm::Sha256 => {
            let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&secret)
                .map_err(|_| PasswordError::InvalidTotp("hmac init failed".into()))?;
            mac.update(&counter);
            mac.finalize().into_bytes().to_vec()
        }
        TotpAlgorithm::Sha512 => {
            let mut mac = <Hmac<Sha512> as Mac>::new_from_slice(&secret)
                .map_err(|_| PasswordError::InvalidTotp("hmac init failed".into()))?;
            mac.update(&counter);
            mac.finalize().into_bytes().to_vec()
        }
    };

    let offset = (digest[digest.len() - 1] & 0x0f) as usize;
    let bin = ((u32::from(digest[offset]) & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);

    let modulo = 10u32.pow(digits);
    let code = format!("{:0width$}", bin % modulo, width = digits as usize);
    let seconds_remaining = period - (unix_secs % period);

    Ok(TotpCode {
        code,
        seconds_remaining,
        period,
    })
}

fn parse_otpauth(uri: &str) -> Result<(String, u32, u64, TotpAlgorithm), PasswordError> {
    let url = Url::parse(uri).map_err(|e| PasswordError::InvalidTotp(e.to_string()))?;
    let mut secret = None;
    let mut digits = 6u32;
    let mut period = 30u64;
    let mut algo = TotpAlgorithm::Sha1;

    for (k, v) in url.query_pairs() {
        match k.to_ascii_lowercase().as_str() {
            "secret" => secret = Some(v.into_owned()),
            "digits" => {
                if let Ok(d) = v.parse::<u32>() {
                    digits = d;
                }
            }
            "period" => {
                if let Ok(p) = v.parse::<u64>() {
                    period = p;
                }
            }
            "algorithm" => match v.to_ascii_uppercase().as_str() {
                "SHA1" => algo = TotpAlgorithm::Sha1,
                "SHA256" => algo = TotpAlgorithm::Sha256,
                "SHA512" => algo = TotpAlgorithm::Sha512,
                _ => {}
            },
            _ => {}
        }
    }

    let secret = secret.ok_or_else(|| PasswordError::InvalidTotp("missing secret param".into()))?;
    Ok((secret, digits, period, algo))
}

fn decode_base32(input: &str) -> Result<Vec<u8>, PasswordError> {
    let mut bits: u32 = 0;
    let mut bit_count: u8 = 0;
    let mut out = Vec::new();

    for ch in input.bytes() {
        let val = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a',
            b'2'..=b'7' => ch - b'2' + 26,
            b'=' | b' ' | b'-' | b'\t' | b'\r' | b'\n' => continue,
            _ => {
                return Err(PasswordError::InvalidTotp(format!(
                    "invalid base32 character '{}'",
                    ch as char
                )));
            }
        };
        bits = (bits << 5) | u32::from(val);
        bit_count += 5;
        if bit_count >= 8 {
            bit_count -= 8;
            out.push(((bits >> bit_count) & 0xff) as u8);
        }
    }

    if out.is_empty() {
        return Err(PasswordError::InvalidTotp("empty base32 secret".into()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_sha1_vector() {
        // RFC 6238 test secret "12345678901234567890" in Base32:
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        let uri = format!("otpauth://totp/Test?secret={secret}&digits=8&period=30&algorithm=SHA1");
        let res = generate_at(&uri, 59).unwrap();
        assert_eq!(res.code, "94287082");
        assert_eq!(res.seconds_remaining, 1);
    }

    #[test]
    fn raw_base32_defaults_to_6_digits_30s() {
        let res = generate_at("JBSW Y3DP EHPK 3PXP", 0).unwrap();
        assert_eq!(res.code.len(), 6);
        assert_eq!(res.period, 30);
    }
}
