//! Scheduling domain logic: alarms that ring at a local time of day, once or on chosen weekdays.
//!
//! Everything is plain data plus pure functions over `(now, time zone)`, so the ringing rules
//! (local time, daylight-saving transitions, snoozes, late wake-ups) are tested without a UI,
//! a clock or a persisted profile. Times are Unix seconds, like the rest of Nitium's stores.

use std::fmt;

use jiff::Timestamp;
use jiff::civil::{Date, Weekday};
pub use jiff::tz::TimeZone;

/// How long a snoozed alarm waits before ringing again.
pub const SNOOZE_SECS: u64 = 10 * 60;
/// How long an alarm keeps ringing before it stops by itself.
pub const RING_TIMEOUT_SECS: u64 = 10 * 60;
/// How late an occurrence may be noticed (e.g. after the computer wakes from sleep) and still
/// ring. Older occurrences are skipped silently.
pub const LATE_GRACE_SECS: u64 = 10 * 60;

/// The system's local time zone (falls back to UTC when it cannot be determined).
pub fn local_time_zone() -> TimeZone {
    TimeZone::system()
}

/// A wall-clock time of day with minute precision (`07:30`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimeOfDay {
    hour: u8,
    minute: u8,
}

impl TimeOfDay {
    pub fn new(hour: u8, minute: u8) -> Option<Self> {
        (hour < 24 && minute < 60).then_some(Self { hour, minute })
    }

    pub fn hour(self) -> u8 {
        self.hour
    }

    pub fn minute(self) -> u8 {
        self.minute
    }

    /// Parses `H:MM` / `HH:MM` (24-hour clock).
    pub fn parse(text: &str) -> Option<Self> {
        let (hour, minute) = text.trim().split_once(':')?;
        if hour.is_empty() || hour.len() > 2 || minute.len() != 2 {
            return None;
        }
        Self::new(hour.parse().ok()?, minute.parse().ok()?)
    }
}

impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.hour, self.minute)
    }
}

/// A day of the week, Monday first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Day {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Day {
    pub const ALL: [Day; 7] = [
        Day::Monday,
        Day::Tuesday,
        Day::Wednesday,
        Day::Thursday,
        Day::Friday,
        Day::Saturday,
        Day::Sunday,
    ];

    /// Position in the week, Monday = 0.
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    /// Stable lowercase token used in persisted files (`"mon"` … `"sun"`).
    pub fn token(self) -> &'static str {
        ["mon", "tue", "wed", "thu", "fri", "sat", "sun"][self.index()]
    }

    pub fn from_token(token: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|day| day.token().eq_ignore_ascii_case(token.trim()))
    }

    /// Short English label (`"Mon"`).
    pub fn short_label(self) -> &'static str {
        ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][self.index()]
    }

    fn from_weekday(weekday: Weekday) -> Self {
        Self::ALL[weekday.to_monday_zero_offset() as usize]
    }
}

/// The weekdays an alarm repeats on. Empty means the alarm rings once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Weekdays(u8);

impl Weekdays {
    pub const NONE: Weekdays = Weekdays(0);
    pub const WORKDAYS: Weekdays = Weekdays(0b001_1111);
    pub const WEEKEND: Weekdays = Weekdays(0b110_0000);
    pub const EVERY_DAY: Weekdays = Weekdays(0b111_1111);

    pub fn from_days(days: impl IntoIterator<Item = Day>) -> Self {
        days.into_iter().fold(Self::NONE, |set, day| set.with(day, true))
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn contains(self, day: Day) -> bool {
        self.0 & (1 << day.index()) != 0
    }

    #[must_use]
    pub fn with(self, day: Day, on: bool) -> Self {
        let bit = 1 << day.index();
        Self(if on { self.0 | bit } else { self.0 & !bit })
    }

    pub fn days(self) -> impl Iterator<Item = Day> {
        Day::ALL.into_iter().filter(move |day| self.contains(*day))
    }

    /// Human-readable summary: `"Once"`, `"Every day"`, `"Weekdays"`, `"Weekends"`, or
    /// the listed days (`"Mon, Wed, Fri"`).
    pub fn summary(self) -> String {
        match self {
            Self::NONE => "Once".to_string(),
            Self::EVERY_DAY => "Every day".to_string(),
            Self::WORKDAYS => "Weekdays".to_string(),
            Self::WEEKEND => "Weekends".to_string(),
            _ => self
                .days()
                .map(Day::short_label)
                .collect::<Vec<_>>()
                .join(", "),
        }
    }
}

/// An alarm: rings at `time` (local wall clock) once, or on each day in `repeat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alarm {
    pub id: String,
    pub label: String,
    /// Free text kept with the alarm (shown when it rings).
    pub note: String,
    pub time: TimeOfDay,
    pub repeat: Weekdays,
    pub enabled: bool,
    /// Occurrences strictly after this instant (Unix seconds) are pending. Set when the alarm is
    /// armed (created, edited, switched on) and advanced past every occurrence it handles.
    pub armed_at: u64,
    /// When set, the alarm rings again at this instant (Unix seconds), whatever `enabled` says.
    pub snoozed_until: Option<u64>,
}

impl Alarm {
    /// A new, enabled one-shot alarm armed at `now`.
    pub fn new(id: impl Into<String>, time: TimeOfDay, now: u64) -> Self {
        Self {
            id: id.into(),
            label: String::new(),
            note: String::new(),
            time,
            repeat: Weekdays::NONE,
            enabled: true,
            armed_at: now,
            snoozed_until: None,
        }
    }

    pub fn is_one_shot(&self) -> bool {
        self.repeat.is_empty()
    }

    /// Display label (falls back to `"Alarm"` when blank).
    pub fn display_label(&self) -> &str {
        let trimmed = self.label.trim();
        if trimmed.is_empty() { "Alarm" } else { trimmed }
    }

    /// The first non-empty line of the note, shortened for one-line previews.
    pub fn note_preview(&self) -> String {
        let line = self.note.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
        if line.chars().count() > 80 {
            format!("{}…", line.chars().take(80).collect::<String>())
        } else {
            line.to_string()
        }
    }

    /// The instant (Unix seconds) this alarm rings next, if any.
    pub fn next_ring(&self, tz: &TimeZone) -> Option<u64> {
        if let Some(until) = self.snoozed_until {
            return Some(until);
        }
        if !self.enabled {
            return None;
        }
        next_occurrence(self.time, self.repeat, self.armed_at, tz)
    }

    /// Switches the alarm on or off. Either way any snooze is cancelled, and switching on
    /// re-arms it so only occurrences after `now` count.
    pub fn set_enabled(&mut self, enabled: bool, now: u64) {
        self.enabled = enabled;
        self.snoozed_until = None;
        if enabled {
            self.armed_at = now;
        }
    }

    /// Changes when the alarm rings; the edited alarm is switched on and re-armed at `now`.
    pub fn reschedule(&mut self, time: TimeOfDay, repeat: Weekdays, now: u64) {
        self.time = time;
        self.repeat = repeat;
        self.set_enabled(true, now);
    }

    /// Rings again [`SNOOZE_SECS`] after `now`.
    pub fn snooze(&mut self, now: u64) {
        self.snoozed_until = Some(now + SNOOZE_SECS);
    }

    /// Consumes the occurrence that came due at or before `now`: clears a snooze, switches a
    /// one-shot alarm off, and moves a repeating alarm past `now`.
    fn consume_due(&mut self, now: u64) {
        if self.snoozed_until.take().is_some() {
            return;
        }
        if self.is_one_shot() {
            self.enabled = false;
        }
        self.armed_at = self.armed_at.max(now);
    }
}

/// The first local occurrence of `time` strictly after `after` (Unix seconds), on any day when
/// `repeat` is empty, otherwise on one of its days.
///
/// A time that does not exist on a day (skipped by a daylight-saving jump) rings at the
/// matching instant after the jump; a time that occurs twice rings on the first.
pub fn next_occurrence(time: TimeOfDay, repeat: Weekdays, after: u64, tz: &TimeZone) -> Option<u64> {
    let after_ts = Timestamp::from_second(i64::try_from(after).ok()?).ok()?;
    let mut date: Date = tz.to_datetime(after_ts).date();
    // Eight days covers a full week plus the start day, even when the start day's own
    // occurrence has already passed.
    for _ in 0..8 {
        if repeat.is_empty() || repeat.contains(Day::from_weekday(date.weekday())) {
            let local = date.at(time.hour as i8, time.minute as i8, 0, 0);
            let ts = tz.to_ambiguous_timestamp(local).compatible().ok()?;
            if ts > after_ts {
                return u64::try_from(ts.as_second()).ok();
            }
        }
        date = date.tomorrow().ok()?;
    }
    None
}

/// An alarm that came due and should ring now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ring {
    pub alarm_id: String,
    /// The instant (Unix seconds) the alarm was due.
    pub due_at: u64,
}

/// What one [`Alarms::evaluate`] pass decided.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evaluation {
    /// Alarms to ring now, in due order.
    pub rings: Vec<Ring>,
    /// Whether any alarm's persisted state changed (so it must be saved).
    pub changed: bool,
}

/// The user's alarms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Alarms {
    items: Vec<Alarm>,
}

impl Alarms {
    pub fn new(items: Vec<Alarm>) -> Self {
        Self { items }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// All alarms in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = &Alarm> {
        self.items.iter()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    pub fn get(&self, id: &str) -> Option<&Alarm> {
        self.items.iter().find(|alarm| alarm.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Alarm> {
        self.items.iter_mut().find(|alarm| alarm.id == id)
    }

    /// Adds `alarm`, replacing any alarm with the same id.
    pub fn insert(&mut self, alarm: Alarm) {
        match self.get_mut(&alarm.id) {
            Some(existing) => *existing = alarm,
            None => self.items.push(alarm),
        }
    }

    pub fn remove(&mut self, id: &str) -> Option<Alarm> {
        let index = self.items.iter().position(|alarm| alarm.id == id)?;
        Some(self.items.remove(index))
    }

    /// All alarms in display order: by time of day, then by id (creation order).
    pub fn sorted(&self) -> Vec<&Alarm> {
        let mut items: Vec<&Alarm> = self.items.iter().collect();
        items.sort_by(|a, b| a.time.cmp(&b.time).then_with(|| a.id.cmp(&b.id)));
        items
    }

    /// The earliest instant any alarm rings next.
    pub fn next_ring(&self, tz: &TimeZone) -> Option<u64> {
        self.items.iter().filter_map(|alarm| alarm.next_ring(tz)).min()
    }

    /// Consumes every occurrence due at or before `now`. Occurrences due within
    /// [`LATE_GRACE_SECS`] ring; older ones are skipped silently.
    pub fn evaluate(&mut self, now: u64, tz: &TimeZone) -> Evaluation {
        let mut evaluation = Evaluation::default();
        for alarm in &mut self.items {
            let Some(due_at) = alarm.next_ring(tz).filter(|&due| due <= now) else {
                continue;
            };
            alarm.consume_due(now);
            evaluation.changed = true;
            if now - due_at <= LATE_GRACE_SECS {
                evaluation.rings.push(Ring {
                    alarm_id: alarm.id.clone(),
                    due_at,
                });
            }
        }
        evaluation.rings.sort_by_key(|ring| ring.due_at);
        evaluation
    }
}

/// When `next` (Unix seconds) falls, relative to `now`, in the local zone:
/// `"Today 07:00"`, `"Tomorrow 07:00"`, or `"Mon 07:00"` within the coming week.
pub fn format_ring_day(next: u64, now: u64, tz: &TimeZone) -> String {
    let (Some(next_dt), Some(now_dt)) = (local_datetime(next, tz), local_datetime(now, tz)) else {
        return String::new();
    };
    let clock = format!("{:02}:{:02}", next_dt.hour(), next_dt.minute());
    let today = now_dt.date();
    let day = next_dt.date();
    if day == today {
        format!("Today {clock}")
    } else if today.tomorrow().is_ok_and(|tomorrow| tomorrow == day) {
        format!("Tomorrow {clock}")
    } else {
        format!("{} {clock}", Day::from_weekday(day.weekday()).short_label())
    }
}

/// Time left until `next` (Unix seconds), rounded up to the minute: `"in 45m"`, `"in 7h 12m"`,
/// `"in 2d 3h"`.
pub fn format_countdown(next: u64, now: u64) -> String {
    let minutes = next.saturating_sub(now).div_ceil(60);
    let (days, hours, mins) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    if days > 0 {
        format!("in {days}d {hours}h")
    } else if hours > 0 {
        format!("in {hours}h {mins}m")
    } else {
        format!("in {mins}m")
    }
}

fn local_datetime(unix_secs: u64, tz: &TimeZone) -> Option<jiff::civil::DateTime> {
    let ts = Timestamp::from_second(i64::try_from(unix_secs).ok()?).ok()?;
    Some(tz.to_datetime(ts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokyo() -> TimeZone {
        TimeZone::posix("JST-9").unwrap()
    }

    fn new_york() -> TimeZone {
        TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap()
    }

    /// Unix seconds of a local wall-clock time in `tz`.
    fn local(tz: &TimeZone, y: i16, mo: i8, d: i8, h: i8, mi: i8) -> u64 {
        let dt = jiff::civil::date(y, mo, d).at(h, mi, 0, 0);
        tz.to_ambiguous_timestamp(dt).compatible().unwrap().as_second() as u64
    }

    fn hm(h: u8, m: u8) -> TimeOfDay {
        TimeOfDay::new(h, m).unwrap()
    }

    #[test]
    fn time_of_day_parse_and_display() {
        assert_eq!(TimeOfDay::parse("7:05"), Some(hm(7, 5)));
        assert_eq!(TimeOfDay::parse(" 23:59 "), Some(hm(23, 59)));
        assert_eq!(TimeOfDay::parse("24:00"), None);
        assert_eq!(TimeOfDay::parse("07:5"), None);
        assert_eq!(TimeOfDay::parse("0700"), None);
        assert_eq!(hm(7, 5).to_string(), "07:05");
    }

    #[test]
    fn weekdays_tokens_and_summary() {
        assert_eq!(Weekdays::NONE.summary(), "Once");
        assert_eq!(Weekdays::WORKDAYS.summary(), "Weekdays");
        assert_eq!(Weekdays::WEEKEND.summary(), "Weekends");
        assert_eq!(Weekdays::EVERY_DAY.summary(), "Every day");
        let set = Weekdays::from_days([Day::Monday, Day::Wednesday, Day::Friday]);
        assert_eq!(set.summary(), "Mon, Wed, Fri");
        assert!(!set.with(Day::Monday, false).contains(Day::Monday));
        for day in Day::ALL {
            assert_eq!(Day::from_token(day.token()), Some(day));
        }
    }

    #[test]
    fn one_shot_rings_at_next_occurrence_of_the_time() {
        let tz = tokyo();
        // Armed at 2026-12-18 (Fri) 06:00 → today 07:00.
        let armed = local(&tz, 2026, 12, 18, 6, 0);
        assert_eq!(
            next_occurrence(hm(7, 0), Weekdays::NONE, armed, &tz),
            Some(local(&tz, 2026, 12, 18, 7, 0))
        );
        // Armed after 07:00 → tomorrow 07:00.
        let armed = local(&tz, 2026, 12, 18, 7, 0);
        assert_eq!(
            next_occurrence(hm(7, 0), Weekdays::NONE, armed, &tz),
            Some(local(&tz, 2026, 12, 19, 7, 0))
        );
    }

    #[test]
    fn repeating_alarm_skips_days_not_in_the_set() {
        let tz = tokyo();
        // Friday 08:00 → workdays alarm at 07:00 next rings Monday 2026-12-21.
        let after = local(&tz, 2026, 12, 18, 8, 0);
        assert_eq!(
            next_occurrence(hm(7, 0), Weekdays::WORKDAYS, after, &tz),
            Some(local(&tz, 2026, 12, 21, 7, 0))
        );
        // Same weekday a week later when only that day is set and today's time has passed.
        let fridays = Weekdays::from_days([Day::Friday]);
        assert_eq!(
            next_occurrence(hm(7, 0), fridays, after, &tz),
            Some(local(&tz, 2026, 12, 25, 7, 0))
        );
    }

    #[test]
    fn daylight_saving_gap_and_overlap() {
        let tz = new_york();
        // 2026-03-08 02:30 does not exist (clocks jump 02:00 → 03:00): rings at 03:30 EDT.
        let after = local(&tz, 2026, 3, 8, 0, 0);
        let due = next_occurrence(hm(2, 30), Weekdays::NONE, after, &tz).unwrap();
        assert_eq!(due, local(&tz, 2026, 3, 8, 3, 30));
        // 2026-11-01 01:30 occurs twice: rings on the first (EDT) one.
        let after = local(&tz, 2026, 11, 1, 0, 0);
        let due = next_occurrence(hm(1, 30), Weekdays::NONE, after, &tz).unwrap();
        assert_eq!(due, after + 90 * 60);
        // Daily 07:00 keeps its wall-clock time across the change.
        let after = local(&tz, 2026, 3, 7, 8, 0);
        let due = next_occurrence(hm(7, 0), Weekdays::EVERY_DAY, after, &tz).unwrap();
        assert_eq!(due, local(&tz, 2026, 3, 8, 7, 0));
        assert_eq!(due - local(&tz, 2026, 3, 7, 7, 0), 23 * 3600);
    }

    #[test]
    fn evaluate_rings_one_shot_once_then_disables_it() {
        let tz = tokyo();
        let mut alarms = Alarms::new(vec![Alarm::new("a", hm(7, 0), local(&tz, 2026, 12, 18, 6, 0))]);
        let due = local(&tz, 2026, 12, 18, 7, 0);

        let early = alarms.evaluate(due - 1, &tz);
        assert_eq!(early, Evaluation::default());

        let eval = alarms.evaluate(due + 3, &tz);
        assert!(eval.changed);
        assert_eq!(eval.rings, vec![Ring { alarm_id: "a".into(), due_at: due }]);
        assert!(!alarms.get("a").unwrap().enabled);
        assert_eq!(alarms.next_ring(&tz), None);
        assert!(alarms.evaluate(due + 3600 * 24, &tz).rings.is_empty());
    }

    #[test]
    fn evaluate_advances_repeating_alarm_to_next_day() {
        let tz = tokyo();
        let mut alarm = Alarm::new("a", hm(7, 0), local(&tz, 2026, 12, 18, 6, 0));
        alarm.repeat = Weekdays::EVERY_DAY;
        let mut alarms = Alarms::new(vec![alarm]);
        let due = local(&tz, 2026, 12, 18, 7, 0);
        assert_eq!(alarms.evaluate(due, &tz).rings.len(), 1);
        assert!(alarms.get("a").unwrap().enabled);
        assert_eq!(alarms.next_ring(&tz), Some(local(&tz, 2026, 12, 19, 7, 0)));
    }

    #[test]
    fn snooze_rings_again_even_for_a_spent_one_shot() {
        let tz = tokyo();
        let mut alarms = Alarms::new(vec![Alarm::new("a", hm(7, 0), local(&tz, 2026, 12, 18, 6, 0))]);
        let due = local(&tz, 2026, 12, 18, 7, 0);
        alarms.evaluate(due, &tz);
        alarms.get_mut("a").unwrap().snooze(due + 30);
        let again = due + 30 + SNOOZE_SECS;
        assert_eq!(alarms.next_ring(&tz), Some(again));
        let eval = alarms.evaluate(again, &tz);
        assert_eq!(eval.rings, vec![Ring { alarm_id: "a".into(), due_at: again }]);
        assert_eq!(alarms.next_ring(&tz), None);
    }

    #[test]
    fn switching_off_cancels_snooze_and_switching_on_rearms() {
        let tz = tokyo();
        let now = local(&tz, 2026, 12, 18, 7, 0);
        let mut alarm = Alarm::new("a", hm(7, 0), now - 3600);
        alarm.snooze(now);
        alarm.set_enabled(false, now);
        assert_eq!(alarm.next_ring(&tz), None);
        alarm.set_enabled(true, now);
        assert_eq!(alarm.next_ring(&tz), Some(local(&tz, 2026, 12, 19, 7, 0)));
    }

    #[test]
    fn late_occurrences_ring_within_grace_and_are_skipped_after() {
        let tz = tokyo();
        let armed = local(&tz, 2026, 12, 18, 6, 0);
        let due = local(&tz, 2026, 12, 18, 7, 0);

        let mut within = Alarms::new(vec![Alarm::new("a", hm(7, 0), armed)]);
        assert_eq!(within.evaluate(due + LATE_GRACE_SECS, &tz).rings.len(), 1);

        // Woken up hours later (or Nitium was not running): a daily alarm skips every
        // missed day at once and waits for the next occurrence, without ringing.
        let mut daily = Alarm::new("b", hm(7, 0), armed);
        daily.repeat = Weekdays::EVERY_DAY;
        let mut late = Alarms::new(vec![Alarm::new("a", hm(7, 0), armed), daily]);
        let now = local(&tz, 2026, 12, 21, 9, 0);
        let eval = late.evaluate(now, &tz);
        assert!(eval.changed);
        assert!(eval.rings.is_empty());
        assert!(!late.get("a").unwrap().enabled);
        assert_eq!(late.next_ring(&tz), Some(local(&tz, 2026, 12, 22, 7, 0)));
    }

    #[test]
    fn sorted_orders_by_time_then_id() {
        let mut alarms = Alarms::default();
        alarms.insert(Alarm::new("2", hm(9, 0), 0));
        alarms.insert(Alarm::new("1", hm(9, 0), 0));
        alarms.insert(Alarm::new("3", hm(6, 30), 0));
        let ids: Vec<&str> = alarms.sorted().iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["3", "1", "2"]);
    }

    #[test]
    fn ring_day_and_countdown_labels() {
        let tz = tokyo();
        let now = local(&tz, 2026, 12, 18, 22, 0); // Friday
        assert_eq!(format_ring_day(local(&tz, 2026, 12, 18, 23, 0), now, &tz), "Today 23:00");
        assert_eq!(format_ring_day(local(&tz, 2026, 12, 19, 7, 0), now, &tz), "Tomorrow 07:00");
        assert_eq!(format_ring_day(local(&tz, 2026, 12, 21, 7, 0), now, &tz), "Mon 07:00");
        assert_eq!(format_countdown(now + 45 * 60, now), "in 45m");
        assert_eq!(format_countdown(now + 7 * 3600 + 12 * 60 - 30, now), "in 7h 12m");
        assert_eq!(format_countdown(now + 2 * 86400 + 3 * 3600, now), "in 2d 3h");
    }
}
