//! The schedule on disk: `<profile>/days/`, one Tomet file per day plus the recurring events.
//!
//! - `YYYY-MM-DD.tmt`: that day's events, the recurring events it skips, and anything else the
//!   person writes there (a daily note) ([`EventFile`]).
//! - `recurring.tmt`: the events that repeat on weekdays.
//! - `state.ctmt`: what ringing has handled ([`RingState`]); Nitium's own, never edited by hand.
//! - `nitium.day@0.1.0.vocabulary.tmt` and `vault.config.tmt`: the folder is a Tomet vault, so
//!   `tomet check` holds the files to the `nitium.day` vocabulary and `tomet format` lays them out
//!   as Nitium does. Nitium keeps the vocabulary current and writes the config when it is missing.

mod codec;
mod state;

use std::fs;
use std::io;
use std::path::Path;

pub use codec::EventFile;
use nitium_schedule::{Date, RingState, Schedule};

use crate::profile::Profile;
use crate::storage;

const VOCABULARY_FILE: &str = "nitium.day@0.1.0.vocabulary.tmt";
const VOCABULARY: &str = include_str!("nitium.day@0.1.0.vocabulary.tmt");
const VAULT_CONFIG_FILE: &str = "vault.config.tmt";
const VAULT_CONFIG: &str = include_str!("vault.config.tmt");

/// The recurring events and every day from `from` on. A file that cannot be read is skipped
/// (and reported), never rewritten.
pub fn load_schedule(profile: &Profile, from: Date) -> Schedule {
    let mut schedule = Schedule::default();
    match read_file(&profile.recurring_path(), None) {
        Ok(Some(file)) => schedule.recurring = file.recurring(),
        Ok(None) => {}
        Err(err) => report(&profile.recurring_path(), &err),
    }
    let dir = profile.days_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return schedule,
        Err(err) => {
            report(&dir, &err);
            return schedule;
        }
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        let Some(date) = day_of(&path).filter(|&date| date >= from) else {
            continue;
        };
        match read_file(&path, Some(date)) {
            Ok(Some(file)) => {
                if let Some(plan) = file.plan() {
                    schedule.days.insert(date, plan);
                }
            }
            Ok(None) => {}
            Err(err) => report(&path, &err),
        }
    }
    schedule
}

/// Edits the day `date`: reads its file (or starts one), applies `edit`, and writes it back, or
/// removes it when nothing is left in it. A file that cannot be read is left alone (`Err`).
pub fn edit_day(
    profile: &Profile,
    date: Date,
    edit: impl FnOnce(&mut EventFile),
) -> io::Result<()> {
    let path = profile.day_path(date);
    let file = read_file(&path, Some(date))?.unwrap_or_else(|| EventFile::new_day(date));
    write_edited(profile, &path, file, edit)
}

/// Edits `recurring.tmt` as [`edit_day`] edits a day.
pub fn edit_recurring(profile: &Profile, edit: impl FnOnce(&mut EventFile)) -> io::Result<()> {
    let path = profile.recurring_path();
    let file = read_file(&path, None)?.unwrap_or_else(EventFile::new_recurring);
    write_edited(profile, &path, file, edit)
}

/// What ringing has handled; a missing or unreadable state starts at `now`, so the past does
/// not ring.
pub fn load_ring_state(profile: &Profile, now: u64) -> RingState {
    fs::read_to_string(profile.ring_state_path())
        .ok()
        .and_then(|text| state::decode(&text))
        .unwrap_or_else(|| RingState::new(now))
}

pub fn save_ring_state(profile: &Profile, ring_state: &RingState) -> io::Result<()> {
    storage::save_text(&profile.ring_state_path(), &state::encode(ring_state))
}

fn write_edited(
    profile: &Profile,
    path: &Path,
    mut file: EventFile,
    edit: impl FnOnce(&mut EventFile),
) -> io::Result<()> {
    edit(&mut file);
    if file.is_empty() {
        return match fs::remove_file(path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        };
    }
    prepare_vault(profile)?;
    storage::save_text(path, &file.to_tmt())
}

/// Keeps the vocabulary current and writes the vault config when there is none (it is the
/// person's to change after that).
fn prepare_vault(profile: &Profile) -> io::Result<()> {
    let dir = profile.days_dir();
    let vocabulary = dir.join(VOCABULARY_FILE);
    if fs::read_to_string(&vocabulary).ok().as_deref() != Some(VOCABULARY) {
        storage::save_text(&vocabulary, VOCABULARY)?;
    }
    let config = dir.join(VAULT_CONFIG_FILE);
    if !config.exists() {
        storage::save_text(&config, VAULT_CONFIG)?;
    }
    Ok(())
}

/// Reads one file of events; `Ok(None)` when there is none.
fn read_file(path: &Path, date: Option<Date>) -> io::Result<Option<EventFile>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    EventFile::parse(date, &text)
        .map(Some)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))
}

/// The date a day file is for: `2026-12-18.tmt`, written exactly so.
fn day_of(path: &Path) -> Option<Date> {
    if path.extension().and_then(|e| e.to_str()) != Some("tmt") {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let date: Date = stem.parse().ok()?;
    (date.to_string() == stem).then_some(date)
}

fn report(path: &Path, err: &io::Error) {
    eprintln!("nitium-store: cannot read {}: {err}", path.display());
}

#[cfg(test)]
mod tests;
