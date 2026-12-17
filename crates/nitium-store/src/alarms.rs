//! Tomet (`.tmt`) persistence for [`nitium_schedule::Alarms`]: one file per alarm,
//! `<profile>/alarms/<id>.tmt`, laid out like a note — the schedule in the header, the alarm's
//! note as the body, kept verbatim:
//!
//! ```text
//! ::kind(nitium.alarm, version: "0.1.0")
//! ::meta(label: "Wake up", time: "07:00", repeat: (mon, tue, wed, thu, fri), enabled: true, armed: "2026-12-18T00:00:00Z")
//!
//! Take the 7:40 train.
//! ```
//!
//! Alarms used to live together in `alarms.ctmt` (Cotomet); that file is migrated once.

use std::fs;
use std::io;

use nitium_core::id::is_valid_id;
use nitium_core::time::{format_iso8601_utc, parse_iso8601_utc};
use nitium_schedule::{Alarm, Alarms, Day, TimeOfDay, Weekdays};
use tomet_ast::{PlainValue, Value};

use crate::profile::Profile;
use crate::storage;

const FILE_HEADER: &str = "::kind(nitium.alarm, version: \"0.1.0\")";

/// Encodes one alarm: `::kind` + `::meta` header, a blank line, then the note verbatim.
pub fn encode_alarm_tmt(alarm: &Alarm) -> String {
    let mut out = String::new();
    out.push_str(FILE_HEADER);
    out.push_str("\n::meta(");
    let label = alarm.label.trim();
    if !label.is_empty() {
        out.push_str("label: ");
        tomet_spelling::write_scalar_string(label, &mut out);
        out.push_str(", ");
    }
    out.push_str("time: ");
    tomet_spelling::write_scalar_string(&alarm.time.to_string(), &mut out);
    if !alarm.repeat.is_empty() {
        let days: Vec<&str> = alarm.repeat.days().map(Day::token).collect();
        out.push_str(", repeat: (");
        out.push_str(&days.join(", "));
        out.push(')');
    }
    out.push_str(if alarm.enabled {
        ", enabled: true"
    } else {
        ", enabled: false"
    });
    out.push_str(", armed: ");
    tomet_spelling::write_scalar_string(&format_iso8601_utc(alarm.armed_at), &mut out);
    if let Some(until) = alarm.snoozed_until {
        out.push_str(", snoozed: ");
        tomet_spelling::write_scalar_string(&format_iso8601_utc(until), &mut out);
    }
    out.push_str(")\n");
    if !alarm.note.is_empty() {
        out.push('\n');
        out.push_str(&alarm.note);
        if !alarm.note.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// Decodes one alarm file, or `None` when its id or time is unusable. Only the header is read
/// as Tomet; everything after the first blank line is the note, verbatim.
pub fn decode_alarm_tmt(id: &str, text: &str) -> Option<Alarm> {
    if !is_valid_id(id) {
        return None;
    }
    let (header, body) = split_header_and_body(text);
    let doc = tomet_ast_parser::parse_document(header).ok()?;
    let meta = doc
        .header
        .iter()
        .find(|attr| attr.name.is_bare_named("meta"))?
        .args
        .as_ref()?;
    let text_of = |key: &str| match meta.get(key).and_then(|v| v.to_plain().ok()) {
        Some(PlainValue::Text(s)) => Some(s),
        _ => None,
    };
    let time = text_of("time").as_deref().and_then(TimeOfDay::parse)?;
    let repeat = meta.get("repeat").map(repeat_days).unwrap_or_default();
    let enabled = match meta.get("enabled").and_then(|v| v.to_plain().ok()) {
        Some(PlainValue::Bool(b)) => b,
        _ => true,
    };
    let note = body
        .strip_suffix("\r\n")
        .or_else(|| body.strip_suffix('\n'))
        .unwrap_or(body)
        .to_string();
    Some(Alarm {
        id: id.to_string(),
        label: text_of("label")
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        note,
        time,
        repeat,
        enabled,
        armed_at: text_of("armed")
            .as_deref()
            .and_then(parse_iso8601_utc)
            .unwrap_or(0),
        snoozed_until: text_of("snoozed").as_deref().and_then(parse_iso8601_utc),
    })
}

fn repeat_days(value: &Value) -> Weekdays {
    let tokens: Vec<String> = match value.to_plain() {
        Ok(PlainValue::Array(items)) => items
            .into_iter()
            .filter_map(|item| match item {
                PlainValue::Text(s) => Some(s),
                _ => None,
            })
            .collect(),
        Ok(PlainValue::Text(s)) => vec![s],
        _ => Vec::new(),
    };
    Weekdays::from_days(tokens.iter().filter_map(|t| Day::from_token(t)))
}

fn split_header_and_body(text: &str) -> (&str, &str) {
    if let Some(pos) = text.find("\r\n\r\n") {
        return (&text[..pos], &text[pos + 4..]);
    }
    if let Some(pos) = text.find("\n\n") {
        return (&text[..pos], &text[pos + 2..]);
    }
    (text, "")
}

/// Loads every `<profile>/alarms/<id>.tmt`, migrating a legacy `alarms.ctmt` first.
pub fn load_alarms(profile: &Profile) -> Alarms {
    migrate_legacy(profile);
    load_existing(profile)
}

/// The per-file alarms on disk (without migrating).
fn load_existing(profile: &Profile) -> Alarms {
    let dir = profile.alarms_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Alarms::default(),
        Err(err) => {
            eprintln!("nitium-store: cannot read {}: {err}", dir.display());
            return Alarms::default();
        }
    };
    let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    let mut alarms = Alarms::default();
    for path in paths {
        if path.extension().and_then(|e| e.to_str()) != Some("tmt") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        match fs::read_to_string(&path) {
            Ok(text) => match decode_alarm_tmt(id, &text) {
                Some(alarm) => alarms.insert(alarm),
                None => eprintln!(
                    "nitium-store: ignoring unreadable alarm {}",
                    path.display()
                ),
            },
            Err(err) => eprintln!("nitium-store: cannot read {}: {err}", path.display()),
        }
    }
    alarms
}

/// Writes every alarm to its own file and removes the files of alarms that no longer exist.
pub fn save_alarms(profile: &Profile, alarms: &Alarms) -> io::Result<()> {
    let dir = profile.alarms_dir();
    fs::create_dir_all(&dir)?;
    for alarm in alarms.iter() {
        storage::save_text(&profile.alarm_path(&alarm.id), &encode_alarm_tmt(alarm))?;
    }
    for path in fs::read_dir(&dir)?.flatten().map(|entry| entry.path()) {
        let stale = path.extension().and_then(|e| e.to_str()) == Some("tmt")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|id| is_valid_id(id) && !alarms.contains(id));
        if stale {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Moves alarms from the old single `alarms.ctmt` into one file each, then removes it.
fn migrate_legacy(profile: &Profile) {
    let path = profile.legacy_alarms_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(legacy) = legacy::decode(&text) else {
        let aside = storage::move_aside_corrupt(&path);
        eprintln!(
            "nitium-store: {} is corrupt; moving it to {}",
            path.display(),
            aside.display()
        );
        return;
    };
    let mut merged = load_existing(profile);
    for alarm in legacy.iter() {
        if !merged.contains(&alarm.id) {
            merged.insert(alarm.clone());
        }
    }
    match save_alarms(profile, &merged) {
        Ok(()) => {
            let _ = fs::remove_file(&path);
        }
        Err(err) => eprintln!("nitium-store: cannot migrate {}: {err}", path.display()),
    }
}

/// Reader for the old `alarms.ctmt` (id-keyed Cotomet tuples).
mod legacy {
    use cotomet::{Member, Tuple, Value};
    use nitium_core::id::is_valid_id;
    use nitium_core::time::parse_iso8601_utc;
    use nitium_schedule::{Alarm, Alarms, Day, TimeOfDay, Weekdays};

    pub(super) fn decode(text: &str) -> cotomet::Result<Alarms> {
        let doc = cotomet::parse_document(text)?;
        let mut alarms = Alarms::default();
        for (id, member) in doc.body.bindings().entries() {
            let Member::Value(Value::Tuple(tuple)) = member else {
                continue;
            };
            if let Some(alarm) = alarm_from_tuple(id, tuple) {
                alarms.insert(alarm);
            }
        }
        Ok(alarms)
    }

    fn alarm_from_tuple(id: &str, tuple: &Tuple) -> Option<Alarm> {
        if !is_valid_id(id) {
            return None;
        }
        let time = tuple
            .get("time")
            .and_then(Value::as_str)
            .and_then(TimeOfDay::parse)?;
        let timestamp = |key: &str| {
            tuple
                .get(key)
                .and_then(Value::as_str)
                .and_then(parse_iso8601_utc)
        };
        let repeat = tuple
            .get("repeat")
            .and_then(Value::as_tuple)
            .map(|days| {
                Weekdays::from_days(
                    days.unnamed()
                        .filter_map(Value::as_str)
                        .filter_map(Day::from_token),
                )
            })
            .unwrap_or_default();
        Some(Alarm {
            id: id.to_string(),
            label: tuple
                .get("label")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
            note: String::new(),
            time,
            repeat,
            enabled: tuple
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            armed_at: timestamp("armed").unwrap_or(0),
            snoozed_until: timestamp("snoozed"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    fn sample() -> Alarms {
        let mut wake = Alarm::new(
            "20261218-070000-a3f1",
            TimeOfDay::new(7, 0).unwrap(),
            1_766_000_000,
        );
        wake.label = "Wake \"up\"".into();
        wake.repeat = Weekdays::WORKDAYS;
        wake.note = "Take the 7:40 train.\n\n::not(a, header)\n- bring [umbrella]".into();
        let mut once = Alarm::new(
            "20261218-070000-b001",
            TimeOfDay::new(22, 45).unwrap(),
            1_766_000_060,
        );
        once.enabled = false;
        once.snoozed_until = Some(1_766_000_600);
        Alarms::new(vec![wake, once])
    }

    #[test]
    fn one_file_per_alarm_round_trips_with_note_verbatim() {
        let profile = Profile::from_dir(scratch_dir("alarms-roundtrip"));
        let alarms = sample();
        save_alarms(&profile, &alarms).unwrap();
        let text = fs::read_to_string(profile.alarm_path("20261218-070000-a3f1")).unwrap();
        assert!(text.starts_with(FILE_HEADER), "{text}");
        assert!(text.contains("repeat: (mon, tue, wed, thu, fri)"), "{text}");
        assert!(text.ends_with("- bring [umbrella]\n"), "{text}");
        assert_eq!(load_alarms(&profile), alarms);
    }

    #[test]
    fn deleted_alarms_lose_their_file() {
        let profile = Profile::from_dir(scratch_dir("alarms-delete"));
        let mut alarms = sample();
        save_alarms(&profile, &alarms).unwrap();
        alarms.remove("20261218-070000-b001");
        save_alarms(&profile, &alarms).unwrap();
        assert!(!profile.alarm_path("20261218-070000-b001").exists());
        assert_eq!(load_alarms(&profile), alarms);
    }

    #[test]
    fn legacy_ctmt_is_migrated_once_and_removed() {
        let profile = Profile::from_dir(scratch_dir("alarms-migrate"));
        fs::create_dir_all(profile.dir()).unwrap();
        fs::write(
            profile.legacy_alarms_path(),
            "::kind(nitium.alarms, version: \"0.1.0\")\n\n\"a1\": (label: Old, time: \"06:30\", repeat: (sat, sun), enabled: false)\n\"../x\": (time: \"07:00\")\n",
        )
        .unwrap();
        let alarms = load_alarms(&profile);
        let a1 = alarms.get("a1").expect("migrated");
        assert_eq!(a1.label, "Old");
        assert_eq!(a1.time, TimeOfDay::new(6, 30).unwrap());
        assert_eq!(a1.repeat, Weekdays::WEEKEND);
        assert!(!a1.enabled);
        assert_eq!(alarms.iter().count(), 1);
        assert!(!profile.legacy_alarms_path().exists());
        assert!(profile.alarm_path("a1").exists());
    }

    #[test]
    fn unusable_files_are_skipped() {
        assert!(decode_alarm_tmt("../x", "::meta(time: \"07:00\")\n").is_none());
        assert!(decode_alarm_tmt("a", "::meta(time: \"25:00\")\n").is_none());
        let alarm = decode_alarm_tmt("a", "::meta(time: \"6:30\")\n").expect("minimal");
        assert!(alarm.enabled);
        assert!(alarm.note.is_empty());
    }
}
