//! Cotomet (`.ctmt`) persistence for [`nitium_schedule::Alarms`] (`alarms.ctmt`).
//!
//! ```text
//! ::kind(nitium.alarms, version: "0.1.0")
//!
//! "20261218-070000-a3f1": (
//!   label: Wake up
//!   time: "07:00"
//!   repeat: (mon, tue, wed, thu, fri)
//!   enabled: true
//!   armed: 2026-12-18T00:00:00Z
//! )
//! ```

use std::fs;
use std::io;

use cotomet::{Member, Scalar, Scope, Tuple, Value};
use nitium_core::id::is_valid_id;
use nitium_core::time::{format_iso8601_utc, parse_iso8601_utc};
use nitium_schedule::{Alarm, Alarms, Day, TimeOfDay, Weekdays};

use crate::profile::Profile;
use crate::storage;

const FILE_HEADER: &str = "::kind(nitium.alarms, version: \"0.1.0\")";

fn text_value(value: impl Into<String>) -> Value {
    Value::Scalar(Scalar::Text(value.into()))
}

fn encode(alarms: &Alarms) -> String {
    let mut items: Vec<&Alarm> = alarms.iter().collect();
    items.sort_by(|a, b| a.id.cmp(&b.id));
    if items.is_empty() {
        return format!("{FILE_HEADER}\n");
    }
    let scope = Scope::from_entries(
        items
            .into_iter()
            .map(|alarm| (alarm.id.clone(), Member::Value(Value::Tuple(alarm_to_tuple(alarm))))),
    );
    format!("{FILE_HEADER}\n\n{}\n", cotomet::print_scope(&scope))
}

fn alarm_to_tuple(alarm: &Alarm) -> Tuple {
    let mut pairs = Vec::with_capacity(6);
    if !alarm.label.trim().is_empty() {
        pairs.push(("label".to_string(), text_value(alarm.label.trim())));
    }
    pairs.push(("time".to_string(), text_value(alarm.time.to_string())));
    if !alarm.repeat.is_empty() {
        let days = alarm.repeat.days().map(|day| text_value(day.token()));
        pairs.push(("repeat".to_string(), Value::Tuple(Tuple::from_unnamed(days))));
    }
    pairs.push(("enabled".to_string(), Value::Scalar(Scalar::Bool(alarm.enabled))));
    pairs.push(("armed".to_string(), text_value(format_iso8601_utc(alarm.armed_at))));
    if let Some(until) = alarm.snoozed_until {
        pairs.push(("snoozed".to_string(), text_value(format_iso8601_utc(until))));
    }
    Tuple::from_named(pairs)
}

fn decode(text: &str) -> cotomet::Result<Alarms> {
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

/// Rebuilds an alarm, or `None` when its id or time is unusable (the entry is dropped).
fn alarm_from_tuple(id: &str, tuple: &Tuple) -> Option<Alarm> {
    if !is_valid_id(id) {
        return None;
    }
    let time = tuple.get("time").and_then(Value::as_str).and_then(TimeOfDay::parse)?;
    let timestamp = |key: &str| tuple.get(key).and_then(Value::as_str).and_then(parse_iso8601_utc);
    let repeat = tuple
        .get("repeat")
        .and_then(Value::as_tuple)
        .map(|days| Weekdays::from_days(days.unnamed().filter_map(Value::as_str).filter_map(Day::from_token)))
        .unwrap_or_default();
    Some(Alarm {
        id: id.to_string(),
        label: tuple
            .get("label")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        time,
        repeat,
        enabled: tuple.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        armed_at: timestamp("armed").unwrap_or(0),
        snoozed_until: timestamp("snoozed"),
    })
}

/// Loads `<profile>/alarms.ctmt` (empty when missing; a corrupt file is moved aside).
pub fn load_alarms(profile: &Profile) -> Alarms {
    let path = profile.alarms_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Alarms::default(),
        Err(err) => {
            eprintln!("nitium-store: cannot read {}: {err}", path.display());
            return Alarms::default();
        }
    };
    match decode(&text) {
        Ok(alarms) => alarms,
        Err(err) => {
            let aside = storage::move_aside_corrupt(&path);
            eprintln!(
                "nitium-store: {} is corrupt ({err}); moving it to {}",
                path.display(),
                aside.display()
            );
            Alarms::default()
        }
    }
}

/// Saves `alarms` to `<profile>/alarms.ctmt`.
pub fn save_alarms(profile: &Profile, alarms: &Alarms) -> io::Result<()> {
    storage::save_text(&profile.alarms_path(), &encode(alarms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    fn sample() -> Alarms {
        let mut wake = Alarm::new("20261218-070000-a3f1", TimeOfDay::new(7, 0).unwrap(), 1_766_000_000);
        wake.label = "Wake \"up\"".into();
        wake.repeat = Weekdays::WORKDAYS;
        let mut once = Alarm::new("20261218-070000-b001", TimeOfDay::new(22, 45).unwrap(), 1_766_000_060);
        once.enabled = false;
        once.snoozed_until = Some(1_766_000_600);
        Alarms::new(vec![wake, once])
    }

    #[test]
    fn round_trip() {
        let profile = Profile::from_dir(scratch_dir("alarms-roundtrip"));
        let alarms = sample();
        save_alarms(&profile, &alarms).unwrap();
        let text = fs::read_to_string(profile.alarms_path()).unwrap();
        assert!(text.starts_with(FILE_HEADER), "{text}");
        assert!(text.contains("\"07:00\""), "{text}");
        assert_eq!(load_alarms(&profile), alarms);
    }

    #[test]
    fn missing_file_is_empty_and_corrupt_file_is_moved_aside() {
        let profile = Profile::from_dir(scratch_dir("alarms-corrupt"));
        assert!(load_alarms(&profile).is_empty());
        fs::create_dir_all(profile.dir()).unwrap();
        fs::write(profile.alarms_path(), "not [[[ cotomet").unwrap();
        assert!(load_alarms(&profile).is_empty());
        assert!(!profile.alarms_path().exists());
    }

    #[test]
    fn entries_with_bad_id_or_time_are_dropped() {
        let text = format!(
            "{FILE_HEADER}\n\n\"../x\": (time: \"07:00\")\nok: (time: \"25:00\")\ngood: (time: \"6:30\")\n"
        );
        let alarms = decode(&text).unwrap();
        assert_eq!(alarms.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["good"]);
        let good = alarms.get("good").unwrap();
        assert!(good.enabled);
        assert_eq!(good.time, TimeOfDay::new(6, 30).unwrap());
    }
}
