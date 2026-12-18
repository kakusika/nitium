//! What ringing has handled, `days/state.ctmt` (Cotomet): Nitium's own bookkeeping, kept out of
//! the files a person edits.
//!
//! ```text
//! ::kind(nitium.ring-state, version: "0.1.0")
//!
//! checked: 2026-12-18T07:00:00Z
//! snoozed: ("2026-12-18/20261218-070000-a3f1": 2026-12-18T07:10:00Z)
//! ```

use std::collections::BTreeMap;

use cotomet::{Member, Scalar, Scope, Tuple, Value};
use nitium_core::time::{format_iso8601_utc, parse_iso8601_utc};
use nitium_schedule::{OccurrenceKey, RingState};

const FILE_HEADER: &str = "::kind(nitium.ring-state, version: \"0.1.0\")";

pub(super) fn encode(state: &RingState) -> String {
    let mut entries = vec![("checked".to_string(), Member::Value(instant(state.checked)))];
    if !state.snoozed.is_empty() {
        let snoozed = Tuple::from_named(
            state
                .snoozed
                .iter()
                .map(|(key, &until)| (key.to_string(), instant(until))),
        );
        entries.push(("snoozed".to_string(), Member::Value(Value::Tuple(snoozed))));
    }
    let scope = Scope::from_entries(entries);
    format!("{FILE_HEADER}\n\n{}\n", cotomet::print_scope(&scope))
}

/// Reads the state; `None` when it is not Cotomet or says no `checked:`.
pub(super) fn decode(text: &str) -> Option<RingState> {
    let doc = cotomet::parse_document(text).ok()?;
    let bindings = doc.body.bindings();
    let checked = match bindings.get("checked")? {
        Member::Value(value) => value.as_str().and_then(parse_iso8601_utc)?,
        Member::Scope(_) => return None,
    };
    let mut snoozed = BTreeMap::new();
    if let Some(Member::Value(Value::Tuple(tuple))) = bindings.get("snoozed") {
        for (key, value) in tuple.bindings().named_values() {
            if let (Some(key), Some(until)) = (
                OccurrenceKey::parse(key),
                value.as_str().and_then(parse_iso8601_utc),
            ) {
                snoozed.insert(key, until);
            }
        }
    }
    Some(RingState { checked, snoozed })
}

fn instant(unix_secs: u64) -> Value {
    Value::Scalar(Scalar::Text(format_iso8601_utc(unix_secs)))
}
