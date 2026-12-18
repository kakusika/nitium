//! Scheduling domain logic: events on a day or on chosen weekdays, and the alarms they ring.
//!
//! - An [`Event`] starts at a time of day, may last until a later one, and may carry an alarm
//!   that rings a [`Lead`] before it starts.
//! - A [`DayPlan`] is one day's events, and the recurring events it skips that day.
//! - A [`Recurring`] event happens on every day of its [`Weekdays`].
//! - A [`Schedule`] is the recurring events plus the day plans loaded; an [`Occurrence`] is one
//!   event on one date, named by an [`OccurrenceKey`] (`2026-12-18/<id>`).
//! - [`RingState`] is what ringing has already handled: the instant it last checked, and the
//!   occurrences snoozed. [`evaluate`] rings the occurrences whose ring instant passed since.
//!
//! Everything is plain data plus pure functions over `(now, time zone)`, so the ringing rules
//! (local time, daylight-saving transitions, snoozes, late wake-ups) are tested without a UI, a
//! clock or a persisted profile. Instants are Unix seconds, like the rest of Nitium's stores. How
//! a time of day and a lead are written is Tomet's `time` and `duration` ([`tomet_type`]).

use std::collections::BTreeMap;
use std::fmt;

use jiff::Timestamp;
pub use jiff::civil::Date;
use jiff::civil::Weekday;
pub use jiff::tz::TimeZone;

/// How long a snoozed alarm waits before ringing again.
pub const SNOOZE_SECS: u64 = 10 * 60;
/// How long an alarm keeps ringing before it stops by itself.
pub const RING_TIMEOUT_SECS: u64 = 10 * 60;
/// How late an occurrence may be noticed (e.g. after the computer wakes from sleep) and still
/// ring. Older occurrences are skipped silently.
pub const LATE_GRACE_SECS: u64 = 10 * 60;

const DAY_SECS: u64 = 24 * 3600;

/// The system's local time zone (falls back to UTC when it cannot be determined).
pub fn local_time_zone() -> TimeZone {
    TimeZone::system()
}

/// Today's date in `tz` at `now` (Unix seconds).
pub fn date_at(now: u64, tz: &TimeZone) -> Option<Date> {
    local_datetime(now, tz).map(|dt| dt.date())
}

/// The wall-clock time of day in `tz` at `now` (Unix seconds).
pub fn time_at(now: u64, tz: &TimeZone) -> Option<TimeOfDay> {
    let dt = local_datetime(now, tz)?;
    TimeOfDay::with_second(dt.hour() as u8, dt.minute() as u8, dt.second() as u8)
}

/// A wall-clock time of day (`07:30`, `07:30:15`), as Tomet's `time` writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimeOfDay {
    hour: u8,
    minute: u8,
    second: u8,
}

impl TimeOfDay {
    pub fn new(hour: u8, minute: u8) -> Option<Self> {
        Self::with_second(hour, minute, 0)
    }

    pub fn with_second(hour: u8, minute: u8, second: u8) -> Option<Self> {
        (hour < 24 && minute < 60 && second < 60).then_some(Self {
            hour,
            minute,
            second,
        })
    }

    pub fn hour(self) -> u8 {
        self.hour
    }

    pub fn minute(self) -> u8 {
        self.minute
    }

    pub fn second(self) -> u8 {
        self.second
    }

    /// Reads a Tomet `time`: `HH:MM` or `HH:MM:SS` (a fraction of a second is dropped).
    pub fn parse(text: &str) -> Option<Self> {
        let parts = tomet_type::datetime::parse_time(text)?;
        Self::with_second(parts.hour, parts.minute, parts.second)
    }

    /// `HH:MM` whatever the seconds, for one-line labels.
    pub fn short(self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }
}

/// `HH:MM`, or `HH:MM:SS` when the seconds are not zero: the Tomet `time` it was read from.
impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.hour, self.minute)?;
        if self.second != 0 {
            write!(f, ":{:02}", self.second)?;
        }
        Ok(())
    }
}

/// How long before an event starts its alarm rings; zero rings at the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Lead(u64);

impl Lead {
    /// Rings when the event starts.
    pub const AT_START: Lead = Lead(0);

    pub fn from_secs(secs: u64) -> Self {
        Self(secs)
    }

    pub fn secs(self) -> u64 {
        self.0
    }

    /// Reads a Tomet `duration` (`0m`, `10m`, `1h30m`).
    pub fn parse(text: &str) -> Option<Self> {
        tomet_type::duration::parse_duration(text).map(Self)
    }

    /// `"At start"`, `"10m before"`, `"1h30m before"`.
    pub fn label(self) -> String {
        if self.0 == 0 {
            "At start".to_string()
        } else {
            format!("{self} before")
        }
    }
}

/// The Tomet `duration` it is written as: `0m` for none, otherwise the shortest form (`1h30m`).
impl fmt::Display for Lead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 0 {
            f.write_str("0m")
        } else {
            f.write_str(&tomet_type::duration::format_duration(self.0))
        }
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

    /// The weekday `date` falls on.
    pub fn of(date: Date) -> Self {
        Self::from_weekday(date.weekday())
    }

    fn from_weekday(weekday: Weekday) -> Self {
        Self::ALL[weekday.to_monday_zero_offset() as usize]
    }
}

/// A set of weekdays (the days a recurring event happens on).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Weekdays(u8);

impl Weekdays {
    pub const NONE: Weekdays = Weekdays(0);
    pub const WORKDAYS: Weekdays = Weekdays(0b001_1111);
    pub const WEEKEND: Weekdays = Weekdays(0b110_0000);
    pub const EVERY_DAY: Weekdays = Weekdays(0b111_1111);

    pub fn from_days(days: impl IntoIterator<Item = Day>) -> Self {
        days.into_iter()
            .fold(Self::NONE, |set, day| set.with(day, true))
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

    /// Human-readable summary: `"Never"`, `"Every day"`, `"Weekdays"`, `"Weekends"`, or the
    /// listed days (`"Mon, Wed, Fri"`).
    pub fn summary(self) -> String {
        match self {
            Self::NONE => "Never".to_string(),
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

/// Something that happens at a time of day: `@event(07:00, until: …, title: …, alarm: …)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub id: String,
    /// When it starts.
    pub at: TimeOfDay,
    /// When it ends, when it says.
    pub until: Option<TimeOfDay>,
    pub title: String,
    /// The alarm: how long before `at` it rings. `None`: no alarm.
    pub alarm: Option<Lead>,
    /// Free text kept with the event (Tomet source, shown when it rings); empty when none.
    pub note: String,
}

impl Event {
    /// An event at `at` with no title, end, alarm or note.
    pub fn new(id: impl Into<String>, at: TimeOfDay) -> Self {
        Self {
            id: id.into(),
            at,
            until: None,
            title: String::new(),
            alarm: None,
            note: String::new(),
        }
    }

    /// Display title (falls back to `"Event"` when blank).
    pub fn display_title(&self) -> &str {
        let trimmed = self.title.trim();
        if trimmed.is_empty() { "Event" } else { trimmed }
    }

    /// `"07:00"` or `"13:00–14:30"`.
    pub fn time_range(&self) -> String {
        match self.until {
            Some(until) => format!("{}–{}", self.at.short(), until.short()),
            None => self.at.short(),
        }
    }

    /// The first non-empty line of the note, shortened for one-line previews.
    pub fn note_preview(&self) -> String {
        let line = self
            .note
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        if line.chars().count() > 80 {
            format!("{}…", line.chars().take(80).collect::<String>())
        } else {
            line.to_string()
        }
    }
}

/// An event that happens on every day of `repeat` (written in `recurring.tmt`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recurring {
    pub event: Event,
    pub repeat: Weekdays,
}

/// One day's plan: its own events, and the ids of the recurring events it skips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayPlan {
    pub date: Date,
    pub events: Vec<Event>,
    pub skips: Vec<String>,
}

impl DayPlan {
    pub fn new(date: Date) -> Self {
        Self {
            date,
            events: Vec::new(),
            skips: Vec::new(),
        }
    }

    pub fn skips(&self, id: &str) -> bool {
        self.skips.iter().any(|skip| skip == id)
    }
}

/// One event on one date: `2026-12-18/<id>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OccurrenceKey {
    pub date: Date,
    pub id: String,
}

impl OccurrenceKey {
    pub fn new(date: Date, id: impl Into<String>) -> Self {
        Self {
            date,
            id: id.into(),
        }
    }

    /// Reads `YYYY-MM-DD/<id>`.
    pub fn parse(text: &str) -> Option<Self> {
        let (date, id) = text.split_once('/')?;
        if !tomet_type::datetime::is_date(date) || id.is_empty() {
            return None;
        }
        Some(Self::new(date.parse().ok()?, id))
    }
}

impl fmt::Display for OccurrenceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.date, self.id)
    }
}

/// One event on one date, from that day's plan or from a recurring event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Occurrence<'a> {
    pub date: Date,
    pub event: &'a Event,
    /// The weekdays it recurs on, when it comes from a recurring event.
    pub repeat: Option<Weekdays>,
}

impl Occurrence<'_> {
    pub fn key(&self) -> OccurrenceKey {
        OccurrenceKey::new(self.date, &self.event.id)
    }

    pub fn is_recurring(&self) -> bool {
        self.repeat.is_some()
    }

    /// When it starts (Unix seconds) in `tz`.
    ///
    /// A time that does not exist on its day (skipped by a daylight-saving jump) is the matching
    /// instant after the jump; a time that occurs twice is the first.
    pub fn start(&self, tz: &TimeZone) -> Option<u64> {
        let at = self.event.at;
        let local = self
            .date
            .at(at.hour as i8, at.minute as i8, at.second as i8, 0);
        let ts = tz.to_ambiguous_timestamp(local).compatible().ok()?;
        u64::try_from(ts.as_second()).ok()
    }

    /// When its alarm rings (Unix seconds) in `tz`; `None` when it has no alarm.
    pub fn ring_at(&self, tz: &TimeZone) -> Option<u64> {
        let lead = self.event.alarm?;
        Some(self.start(tz)?.saturating_sub(lead.secs()))
    }
}

/// Everything there is to ring from: the recurring events and the day plans loaded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Schedule {
    pub recurring: Vec<Recurring>,
    pub days: BTreeMap<Date, DayPlan>,
}

impl Schedule {
    pub fn day(&self, date: Date) -> Option<&DayPlan> {
        self.days.get(&date)
    }

    pub fn recurring(&self, id: &str) -> Option<&Recurring> {
        self.recurring.iter().find(|r| r.event.id == id)
    }

    /// Whether any event (on a day or recurring) has the id `id`.
    pub fn has_id(&self, id: &str) -> bool {
        self.recurring(id).is_some()
            || self
                .days
                .values()
                .any(|day| day.events.iter().any(|event| event.id == id))
    }

    /// The events of `date`: its own, and the recurring ones on its weekday it does not skip, by
    /// start time (then end, then id).
    pub fn occurrences_on(&self, date: Date) -> Vec<Occurrence<'_>> {
        let plan = self.day(date);
        let weekday = Day::of(date);
        let mut out: Vec<Occurrence<'_>> = plan
            .into_iter()
            .flat_map(|plan| plan.events.iter())
            .map(|event| Occurrence {
                date,
                event,
                repeat: None,
            })
            .chain(
                self.recurring
                    .iter()
                    .filter(|r| r.repeat.contains(weekday))
                    .filter(|r| !plan.is_some_and(|plan| plan.skips(&r.event.id)))
                    .map(|r| Occurrence {
                        date,
                        event: &r.event,
                        repeat: Some(r.repeat),
                    }),
            )
            .collect();
        out.sort_by(|a, b| {
            (a.event.at, a.event.until, &a.event.id).cmp(&(b.event.at, b.event.until, &b.event.id))
        });
        out
    }

    /// The occurrence `key` names, when it still happens.
    pub fn occurrence(&self, key: &OccurrenceKey) -> Option<Occurrence<'_>> {
        self.occurrences_on(key.date)
            .into_iter()
            .find(|occurrence| occurrence.event.id == key.id)
    }

    /// The longest lead of any alarm, in whole days rounded up: how far past a window the dates
    /// whose alarms ring in it reach.
    fn lead_days(&self) -> u64 {
        let longest = self
            .recurring
            .iter()
            .map(|r| &r.event)
            .chain(self.days.values().flat_map(|day| day.events.iter()))
            .filter_map(|event| event.alarm)
            .map(Lead::secs)
            .max()
            .unwrap_or(0);
        longest.div_ceil(DAY_SECS)
    }

    /// Every occurrence whose alarm rings in `(after, upto]`, with that instant.
    fn rings_between(&self, after: u64, upto: u64, tz: &TimeZone) -> Vec<(u64, OccurrenceKey)> {
        let (Some(first), Some(last)) = (
            date_at(after, tz).and_then(|d| d.yesterday().ok()),
            date_at(upto.saturating_add(self.lead_days() * DAY_SECS), tz)
                .and_then(|d| d.tomorrow().ok()),
        ) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut date = first;
        while date <= last {
            for occurrence in self.occurrences_on(date) {
                if let Some(ring) = occurrence.ring_at(tz)
                    && ring > after
                    && ring <= upto
                {
                    out.push((ring, occurrence.key()));
                }
            }
            let Ok(next) = date.tomorrow() else { break };
            date = next;
        }
        out
    }

    /// The first alarm to ring after `after`: the earliest of the occurrences' ring instants and
    /// the snoozes, with the occurrence it rings for.
    pub fn next_ring(
        &self,
        state: &RingState,
        after: u64,
        tz: &TimeZone,
    ) -> Option<(u64, OccurrenceKey)> {
        let snoozed = state
            .snoozed
            .iter()
            .map(|(key, &until)| (until, key.clone()))
            .min();
        // A recurring event happens within a week; a day plan is wherever it is.
        let horizon = after.saturating_add((8 + self.lead_days()) * DAY_SECS).max(
            self.days
                .keys()
                .next_back()
                .and_then(|last| end_of(*last, tz))
                .unwrap_or(0),
        );
        let ringing = self.rings_between(after, horizon, tz).into_iter().min();
        match (snoozed, ringing) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// What ringing has already handled, kept between runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingState {
    /// Occurrences whose alarm rings at or before this instant (Unix seconds) are handled.
    pub checked: u64,
    /// Occurrences snoozed, with the instant each rings again.
    pub snoozed: BTreeMap<OccurrenceKey, u64>,
}

impl RingState {
    /// A state that has handled everything up to `now`: the past does not ring.
    pub fn new(now: u64) -> Self {
        Self {
            checked: now,
            snoozed: BTreeMap::new(),
        }
    }

    /// Rings `key` again [`SNOOZE_SECS`] after `now`.
    pub fn snooze(&mut self, key: OccurrenceKey, now: u64) {
        self.snoozed.insert(key, now + SNOOZE_SECS);
    }
}

/// An occurrence whose alarm came due and should ring now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ring {
    pub key: OccurrenceKey,
    /// The instant (Unix seconds) it was due.
    pub due_at: u64,
}

/// What one [`evaluate`] pass decided.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evaluation {
    /// Occurrences to ring now, in due order.
    pub rings: Vec<Ring>,
    /// Whether the state handled something it must keep (so it must be saved).
    pub changed: bool,
}

/// Rings every occurrence whose alarm came due since `state.checked`, and every snooze that ran
/// out, then moves `state.checked` to `now`. Those due within [`LATE_GRACE_SECS`] ring; older
/// ones are passed over silently. A snooze of an occurrence that no longer happens is dropped.
/// A clock set back moves `checked` back with it, so nothing ahead is missed.
pub fn evaluate(schedule: &Schedule, state: &mut RingState, now: u64, tz: &TimeZone) -> Evaluation {
    let mut evaluation = Evaluation::default();
    let ring = |key: OccurrenceKey, due_at: u64, evaluation: &mut Evaluation| {
        evaluation.changed = true;
        if now - due_at <= LATE_GRACE_SECS && !evaluation.rings.iter().any(|r| r.key == key) {
            evaluation.rings.push(Ring { key, due_at });
        }
    };

    let due: Vec<(OccurrenceKey, u64)> = state
        .snoozed
        .iter()
        .filter(|&(_, &until)| until <= now)
        .map(|(key, &until)| (key.clone(), until))
        .collect();
    for (key, until) in due {
        state.snoozed.remove(&key);
        if schedule.occurrence(&key).is_some() {
            ring(key, until, &mut evaluation);
        } else {
            evaluation.changed = true;
        }
    }

    // Anything older than the grace is passed over anyway; looking no further back keeps a
    // first run after months away from walking every day in between.
    let after = state.checked.max(now.saturating_sub(LATE_GRACE_SECS + 1));
    if now > after {
        for (due_at, key) in schedule.rings_between(after, now, tz) {
            ring(key, due_at, &mut evaluation);
        }
    }
    // Occurrences passed over need not be kept: on the next run they are older still, and passed
    // over again. Only a ring, or a snooze used up, is a change.
    state.checked = now;
    evaluation.rings.sort_by_key(|r| r.due_at);
    evaluation
}

/// When `next` (Unix seconds) falls, relative to `now`, in the local zone:
/// `"Today 07:00"`, `"Tomorrow 07:00"`, `"Mon 07:00"` within the coming week, or the date.
pub fn format_ring_day(next: u64, now: u64, tz: &TimeZone) -> String {
    let (Some(next_dt), Some(now_dt)) = (local_datetime(next, tz), local_datetime(now, tz)) else {
        return String::new();
    };
    let clock = format!("{:02}:{:02}", next_dt.hour(), next_dt.minute());
    format!("{} {clock}", format_day(next_dt.date(), now_dt.date()))
}

/// `"Today"`, `"Tomorrow"`, `"Yesterday"`, the weekday within the coming week (`"Mon"`), or the
/// date (`"2027-01-04"`).
pub fn format_day(date: Date, today: Date) -> String {
    if date == today {
        "Today".to_string()
    } else if today.tomorrow().is_ok_and(|d| d == date) {
        "Tomorrow".to_string()
    } else if today.yesterday().is_ok_and(|d| d == date) {
        "Yesterday".to_string()
    } else if date > today && (date - today).get_days() < 7 {
        Day::of(date).short_label().to_string()
    } else {
        date.to_string()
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

/// The last instant (Unix seconds) of `date` in `tz`.
fn end_of(date: Date, tz: &TimeZone) -> Option<u64> {
    let next = date.tomorrow().ok()?.at(0, 0, 0, 0);
    let ts = tz.to_ambiguous_timestamp(next).compatible().ok()?;
    u64::try_from(ts.as_second()).ok()?.checked_sub(1)
}

#[cfg(test)]
mod tests;
