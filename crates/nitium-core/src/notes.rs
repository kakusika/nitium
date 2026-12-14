//! Built-in user notes (`nitium://notes` and `nitium://note/<id>`), stored as
//! one Tomet (`.tmt`) file per note under `<profile>/notes/<id>.tmt`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tomet_ast::{Document, PlainValue, Value};

use crate::profile::Profile;
use crate::storage;

const FILE_HEADER: &str = "::kind(nitium.note, version: \"0.1.0\")";
pub const UNTITLED_NOTE_TITLE: &str = "Untitled Note";

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A single user note persisted as `<profile>/notes/<id>.tmt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub id: String,
    pub title: String,
    pub body: String,
    pub created_at: u64,
    pub updated_at: u64,
}

impl Note {
    /// Display title for tab bars and lists (falls back to `"Untitled Note"` when blank).
    pub fn display_title(&self) -> &str {
        let trimmed = self.title.trim();
        if trimmed.is_empty() {
            UNTITLED_NOTE_TITLE
        } else {
            trimmed
        }
    }

    /// Short single-line preview extracted from the first non-empty line of the body.
    pub fn preview(&self) -> String {
        self.body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| {
                if line.chars().count() > 100 {
                    let s: String = line.chars().take(100).collect();
                    format!("{s}…")
                } else {
                    line.to_string()
                }
            })
            .unwrap_or_default()
    }
}

/// Validates a note ID so it is safe to use in `nitium://note/<id>` and as a filename stem.
pub fn is_valid_note_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Formats `unix_secs` as an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_iso8601_utc(unix_secs: u64) -> String {
    let (year, month, day, hour, minute, second) = decompose_utc(unix_secs);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Formats `unix_secs` as a compact human-readable UTC date/time (`YYYY-MM-DD HH:MM`).
pub fn format_display_date(unix_secs: u64) -> String {
    if unix_secs == 0 {
        return String::new();
    }
    let (year, month, day, hour, minute, _) = decompose_utc(unix_secs);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

/// Parses an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) back to Unix seconds.
pub fn parse_iso8601_utc(text: &str) -> Option<u64> {
    let bytes = text.trim().as_bytes();
    if bytes.len() != 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return None;
    }
    let year: i64 = text[0..4].parse().ok()?;
    let month: u32 = text[5..7].parse().ok()?;
    let day: u32 = text[8..10].parse().ok()?;
    let hour: u64 = text[11..13].parse().ok()?;
    let minute: u64 = text[14..16].parse().ok()?;
    let second: u64 = text[17..19].parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn decompose_utc(unix_secs: u64) -> (i64, u32, u32, u64, u64, u64) {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, hour, minute, second)
}

/// Howard Hinnant's civil-from-days algorithm (epoch 1970-01-01).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Generates an immutable, filesystem-safe note ID (`YYYYMMDD-HHMMSS-<4hex>`).
pub fn generate_note_id(now_unix: u64, exists: impl Fn(&str) -> bool) -> String {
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

/// Encodes a [`Note`] as a Tomet (`.tmt`) file: `::kind` + `::meta` header,
/// blank line, then raw UTF-8 body so arbitrary in-progress text never corrupts parsing.
pub fn encode_note_tmt(note: &Note) -> String {
    let mut out = String::new();
    out.push_str(FILE_HEADER);
    out.push('\n');
    out.push_str("::meta(title: ");
    tomet_spelling::write_scalar_string(&note.title, &mut out);
    out.push_str(", created: ");
    tomet_spelling::write_scalar_string(&format_iso8601_utc(note.created_at), &mut out);
    out.push_str(", updated: ");
    tomet_spelling::write_scalar_string(&format_iso8601_utc(note.updated_at), &mut out);
    out.push_str(")\n\n");
    out.push_str(&note.body);
    if !note.body.is_empty() && !note.body.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Decodes a `.tmt` note file. Only the leading `::kind` / `::meta` header block is parsed
/// as Tomet; everything after the first blank line is preserved verbatim as the body.
pub fn decode_note_tmt(id: &str, text: &str) -> Note {
    let (header, body_raw) = split_header_and_body(text);
    let mut title = String::new();
    let mut created_at = 0u64;
    let mut updated_at = 0u64;

    if let Ok(doc) = tomet_ast_parser::parse_document(header) {
        extract_meta(&doc, &mut title, &mut created_at, &mut updated_at);
    }

    let body = body_raw
        .strip_suffix("\r\n")
        .or_else(|| body_raw.strip_suffix('\n'))
        .unwrap_or(body_raw)
        .to_string();

    Note {
        id: id.to_string(),
        title,
        body,
        created_at,
        updated_at,
    }
}

fn split_header_and_body(text: &str) -> (&str, &str) {
    if !text.starts_with("::") {
        return ("", text);
    }
    if let Some(pos) = text.find("\r\n\r\n") {
        return (&text[..pos], &text[pos + 4..]);
    }
    if let Some(pos) = text.find("\n\n") {
        return (&text[..pos], &text[pos + 2..]);
    }
    (text, "")
}

fn extract_meta(doc: &Document, title: &mut String, created_at: &mut u64, updated_at: &mut u64) {
    for attr in &doc.header {
        if !attr.name.is_bare_named("meta") {
            continue;
        }
        let Some(args) = &attr.args else {
            continue;
        };
        if let Some(s) = args.get("title").and_then(value_as_string) {
            *title = s;
        }
        if let Some(ts) = args
            .get("created")
            .and_then(value_as_string)
            .and_then(|s| parse_iso8601_utc(&s))
        {
            *created_at = ts;
        }
        if let Some(ts) = args
            .get("updated")
            .and_then(value_as_string)
            .and_then(|s| parse_iso8601_utc(&s))
        {
            *updated_at = ts;
        }
    }
}

fn value_as_string(value: &Value) -> Option<String> {
    let PlainValue::Text(s) = value.to_plain().ok()? else {
        return None;
    };
    Some(s)
}

/// In-memory index of all notes loaded from `<profile>/notes/*.tmt`.
#[derive(Debug, Default, Clone)]
pub struct NotesStore {
    notes: HashMap<String, Note>,
}

impl NotesStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads every `<id>.tmt` file in `<profile>/notes/`.
    pub fn load(profile: &Profile) -> Self {
        let dir = profile.notes_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                eprintln!("nitium-core: cannot read {}: {err}", dir.display());
                return Self::default();
            }
        };

        let mut notes = HashMap::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("tmt") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !is_valid_note_id(stem) {
                continue;
            }
            match fs::read_to_string(&path) {
                Ok(text) => {
                    let note = decode_note_tmt(stem, &text);
                    notes.insert(note.id.clone(), note);
                }
                Err(err) => {
                    eprintln!("nitium-core: cannot read {}: {err}", path.display());
                }
            }
        }
        Self { notes }
    }

    pub fn get(&self, id: &str) -> Option<&Note> {
        self.notes.get(id)
    }

    /// Creates a new empty note with an immutable ID and persists it if `profile` is given.
    pub fn create(&mut self, profile: Option<&Profile>, now: u64) -> Note {
        let id = generate_note_id(now, |cand| self.notes.contains_key(cand));
        let note = Note {
            id: id.clone(),
            title: String::new(),
            body: String::new(),
            created_at: now,
            updated_at: now,
        };
        self.notes.insert(id.clone(), note.clone());
        if let Some(profile) = profile {
            let _ = self.save_note(profile, &id);
        }
        note
    }

    /// Ensures a note with `id` exists (used when opening a `nitium://note/<id>` URL directly).
    pub fn get_or_create(&mut self, id: &str, profile: Option<&Profile>, now: u64) -> Option<Note> {
        if !is_valid_note_id(id) {
            return None;
        }
        if let Some(existing) = self.notes.get(id) {
            return Some(existing.clone());
        }
        let note = Note {
            id: id.to_string(),
            title: String::new(),
            body: String::new(),
            created_at: now,
            updated_at: now,
        };
        self.notes.insert(note.id.clone(), note.clone());
        if let Some(profile) = profile {
            let _ = self.save_note(profile, id);
        }
        Some(note)
    }

    /// Updates a note's title and/or body in memory and bumps `updated_at`.
    pub fn update(
        &mut self,
        id: &str,
        title: Option<String>,
        body: Option<String>,
        now: u64,
    ) -> Option<&Note> {
        let note = self.notes.get_mut(id)?;
        let mut changed = false;
        if let Some(t) = title
            && note.title != t
        {
            note.title = t;
            changed = true;
        }
        if let Some(b) = body
            && note.body != b
        {
            note.body = b;
            changed = true;
        }
        if changed {
            note.updated_at = now;
        }
        Some(note)
    }

    /// Writes a single note atomically to `<profile>/notes/<id>.tmt`.
    pub fn save_note(&self, profile: &Profile, id: &str) -> io::Result<()> {
        let Some(note) = self.notes.get(id) else {
            return Ok(());
        };
        storage::save_text(&profile.note_path(id), &encode_note_tmt(note))
    }

    /// Deletes a note from memory and removes `<profile>/notes/<id>.tmt` if present.
    pub fn delete(&mut self, profile: Option<&Profile>, id: &str) -> bool {
        let removed = self.notes.remove(id).is_some();
        if let Some(profile) = profile {
            let path = profile.note_path(id);
            let _ = fs::remove_file(path);
        }
        removed
    }

    /// Returns notes matching `query` (case-insensitive substring match against title or body),
    /// ordered by `updated_at` descending then `id` descending.
    pub fn search(&self, query: &str) -> Vec<&Note> {
        let q = query.trim().to_lowercase();
        let mut items: Vec<&Note> = self
            .notes
            .values()
            .filter(|note| {
                if q.is_empty() {
                    return true;
                }
                note.title.to_lowercase().contains(&q) || note.body.to_lowercase().contains(&q)
            })
            .collect();
        items.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_profile(label: &str) -> Profile {
        let dir = std::env::temp_dir().join(format!(
            "nitium-notes-test-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        Profile::from_dir(dir)
    }

    #[test]
    fn valid_and_invalid_note_ids() {
        assert!(is_valid_note_id("20261215-005400-a3f1"));
        assert!(is_valid_note_id("my_note_1"));
        assert!(!is_valid_note_id(""));
        assert!(!is_valid_note_id("../secret"));
        assert!(!is_valid_note_id("a/b"));
        assert!(!is_valid_note_id("note with spaces"));
    }

    #[test]
    fn tmt_round_trip_preserves_quotes_and_broken_syntax_in_body() {
        let note = Note {
            id: "20261215-005400-1234".into(),
            title: "Quote \"test\" & title".into(),
            body: "::unclosed(\nLine 2 with \"quotes\" and [brackets]\n\nParagraph 2".into(),
            created_at: 1_765_760_040,
            updated_at: 1_765_760_100,
        };
        let encoded = encode_note_tmt(&note);
        assert!(encoded.starts_with(FILE_HEADER));
        let decoded = decode_note_tmt(&note.id, &encoded);
        assert_eq!(decoded, note);
    }

    #[test]
    fn store_create_update_search_persist_and_delete() {
        let profile = scratch_profile("lifecycle");
        let mut store = NotesStore::new();
        let n1 = store.create(Some(&profile), 1_700_000_000);
        let n2 = store.create(Some(&profile), 1_700_000_100);
        assert_ne!(n1.id, n2.id);

        store.update(&n1.id, Some("Rust Notes".into()), Some("Borrow checker".into()), 1_700_000_200);
        store.save_note(&profile, &n1.id).unwrap();
        store.update(&n2.id, Some("Shopping".into()), Some("Milk and eggs".into()), 1_700_000_150);
        store.save_note(&profile, &n2.id).unwrap();

        let reloaded = NotesStore::load(&profile);
        let all = reloaded.search("");
        assert_eq!(all.len(), 2);
        // Most recently updated first.
        assert_eq!(all[0].id, n1.id);
        assert_eq!(all[0].title, "Rust Notes");
        assert_eq!(all[0].body, "Borrow checker");

        let hits = reloaded.search("milk");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, n2.id);

        let mut store2 = reloaded;
        assert!(store2.delete(Some(&profile), &n1.id));
        assert!(NotesStore::load(&profile).get(&n1.id).is_none());

        let _ = fs::remove_dir_all(profile.dir());
    }
}
