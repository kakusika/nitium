//! Pure browser domain logic with zero external crate dependencies.
//!
//! Everything here is plain data and pure functions so it can be tested quickly
//! (`cargo test -p nitium-core`) without building any UI, storage, or rendering engine.

pub mod find;
pub mod id;
pub mod input;
pub mod menus;
pub mod shortcuts;
pub mod tabs;
pub mod time;
pub mod zoom;

/// Seconds since the Unix epoch. Stores take the time as a parameter so tests stay deterministic.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
