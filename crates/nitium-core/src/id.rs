//! Filesystem-safe, timestamp-prefixed identifier generation shared by notes and workspaces.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::time::decompose_utc;

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Validates an identifier so it is safe to use in `nitium://` URLs and as a filename stem.
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Generates an immutable, filesystem-safe ID (`YYYYMMDD-HHMMSS-<4hex>`).
pub fn generate_id(now_unix: u64, exists: impl Fn(&str) -> bool) -> String {
    let (year, month, day, hour, minute, second) = decompose_utc(now_unix);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos()) as u64;
    for _ in 0..256 {
        let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
        let salt = ((nanos ^ (seq.wrapping_mul(0x9E37_79B9))) & 0xFFFF) as u16;
        let candidate =
            format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{salt:04x}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{seq:x}")
}
