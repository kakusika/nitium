//! Schedule page (`nitium://schedule`): the coming week's events, the recurring events, the event
//! editor, and ringing alarms.
//!
//! One [`ScheduleCenter`] per process reads the schedule from the profile's `days/` folder, rings
//! the alarms that come due and keeps every window's `ScheduleLogic` in sync. The folder is read
//! again at every check, so a day file edited in a text editor shows up (and rings) within
//! [`MAX_CHECK_INTERVAL_SECS`]. Sound and OS notifications are the host's job: it is handed the
//! full set of ringing alarms whenever that set changes
//! ([`BrowserHost::on_alarms_ringing`](super::BrowserHost::on_alarms_ringing)).

use std::cell::{Ref, RefCell};
use std::io;
use std::rc::{Rc, Weak};
use std::time::Duration;

use nitium_core::id::generate_id;
use nitium_core::unix_now;
use nitium_schedule::{
    Date, Day, Event, LATE_GRACE_SECS, Lead, OccurrenceKey, RING_TIMEOUT_SECS, RingState, Schedule,
    TimeOfDay, TimeZone, Weekdays, date_at, evaluate, format_countdown, format_day,
    format_ring_day, local_time_zone,
};
use nitium_store::days::{
    edit_day, edit_recurring, load_ring_state, load_schedule, save_ring_state,
};
use nitium_store::profile::Profile;
use slint::{Model, ModelRc, VecModel};

use crate::{EventItem, LeadOption, RecurringItem, RingingAlarmItem, ScheduleDay};

use super::BrowserApp;

/// Longest wait between two checks, so edits to the day files, suspend/resume and wall-clock
/// changes are noticed and the "in 7h 12m" countdowns stay fresh.
const MAX_CHECK_INTERVAL_SECS: u64 = 30;
/// How many days the page shows, today first.
const DAYS_SHOWN: usize = 7;
/// The leads the editor offers, in seconds: at the start, 5, 10, 15 and 30 minutes, an hour.
const LEADS: [u64; 6] = [0, 300, 600, 900, 1800, 3600];
/// The editor's key for a recurring event: `recurring/<id>`.
const RECURRING_PREFIX: &str = "recurring/";

/// An alarm that is ringing right now, as handed to the host for sound and notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingingAlarm {
    /// The occurrence it rings for (`"2026-12-18/<id>"`).
    pub id: String,
    /// The event's title.
    pub label: String,
    /// When the event starts (`"07:00"`).
    pub time: String,
    /// The event's note (empty when it has none).
    pub note: String,
}

/// Receives every alarm ringing now whenever that set changes (empty: all stopped), with a
/// handle that stops or snoozes them from outside a window (an OS notification's buttons).
pub type AlarmsRingingFn = dyn Fn(&[RingingAlarm], &AlarmControl);

/// Stops or snoozes ringing alarms on behalf of the host, exactly like the in-app buttons.
/// Use it on the UI thread; it does nothing once the browser has shut down.
#[derive(Clone)]
pub struct AlarmControl {
    center: Weak<ScheduleCenter>,
}

impl AlarmControl {
    /// Stops the ringing alarm `id`.
    pub fn stop(&self, id: &str) {
        if let Some(center) = self.center.upgrade() {
            center.stop(id);
        }
    }

    /// Stops the ringing alarm `id` and rings it again after
    /// [`SNOOZE_SECS`](nitium_schedule::SNOOZE_SECS).
    pub fn snooze(&self, id: &str) {
        if let Some(center) = self.center.upgrade() {
            center.snooze(id);
        }
    }
}

/// Where an edited event was: one day's file, or the recurring events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Origin {
    Day(Date, String),
    Recurring(String),
}

impl Origin {
    /// Reads the editor's key: `2026-12-18/<id>` or `recurring/<id>`.
    fn parse(key: &str) -> Option<Self> {
        if let Some(id) = key.strip_prefix(RECURRING_PREFIX) {
            return (!id.is_empty()).then(|| Self::Recurring(id.to_string()));
        }
        let key = OccurrenceKey::parse(key)?;
        Some(Self::Day(key.date, key.id))
    }

    fn key(&self) -> String {
        match self {
            Self::Day(date, id) => OccurrenceKey::new(*date, id).to_string(),
            Self::Recurring(id) => format!("{RECURRING_PREFIX}{id}"),
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Day(_, id) | Self::Recurring(id) => id,
        }
    }
}

/// What the editor saves: the event, and where it goes (`repeat` empty: on `date`).
pub(crate) struct EventEdit {
    pub origin: Option<Origin>,
    pub date: Date,
    pub event: Event,
    pub repeat: Weekdays,
}

/// The process-wide schedule shared by every window.
pub(crate) struct ScheduleCenter {
    weak_self: Weak<ScheduleCenter>,
    profile: Option<Profile>,
    schedule: RefCell<Schedule>,
    state: RefCell<RingState>,
    /// Ringing alarms with the instant (Unix seconds) each started ringing.
    ringing: RefCell<Vec<(RingingAlarm, u64)>>,
    timer: slint::Timer,
    windows: Rc<RefCell<Vec<Weak<BrowserApp>>>>,
    announce: Rc<AlarmsRingingFn>,
}

impl ScheduleCenter {
    pub(crate) fn new(
        profile: Option<Profile>,
        windows: Rc<RefCell<Vec<Weak<BrowserApp>>>>,
        announce: Rc<AlarmsRingingFn>,
    ) -> Rc<Self> {
        let now = unix_now();
        let state = profile
            .as_ref()
            .map(|profile| load_ring_state(profile, now))
            .unwrap_or_else(|| RingState::new(now));
        let center = Rc::new_cyclic(|weak| Self {
            weak_self: weak.clone(),
            profile,
            schedule: RefCell::new(Schedule::default()),
            state: RefCell::new(state),
            ringing: RefCell::new(Vec::new()),
            timer: slint::Timer::default(),
            windows,
            announce,
        });
        center.reload(now, &local_time_zone());
        center
    }

    /// Runs the first check (ringing what came due within the grace while Nitium was closed)
    /// and keeps checking from then on.
    pub(crate) fn start(&self) {
        self.check();
    }

    pub(crate) fn schedule(&self) -> Ref<'_, Schedule> {
        self.schedule.borrow()
    }

    fn is_snoozed(&self, key: &OccurrenceKey) -> bool {
        self.state.borrow().snoozed.contains_key(key)
    }

    fn ringing_alarms(&self) -> Vec<RingingAlarm> {
        self.ringing
            .borrow()
            .iter()
            .map(|(alarm, _)| alarm.clone())
            .collect()
    }

    /// Reads the schedule again: the recurring events, and the days from two days back on (an
    /// alarm in the grace just after midnight may belong to yesterday).
    fn reload(&self, now: u64, tz: &TimeZone) {
        let Some(profile) = &self.profile else {
            return;
        };
        let from = date_at(now.saturating_sub(LATE_GRACE_SECS), tz)
            .and_then(|date| date.yesterday().ok())
            .unwrap_or(Date::MIN);
        *self.schedule.borrow_mut() = load_schedule(profile, from);
    }

    /// Reads the schedule, rings every alarm that came due, stops alarms that rang too long,
    /// refreshes all windows and schedules the next check.
    fn check(&self) {
        let now = unix_now();
        let tz = local_time_zone();
        self.reload(now, &tz);
        let evaluation = evaluate(
            &self.schedule.borrow(),
            &mut self.state.borrow_mut(),
            now,
            &tz,
        );
        if evaluation.changed {
            self.save_state();
        }

        let mut ringing_changed = false;
        {
            let schedule = self.schedule.borrow();
            let mut ringing = self.ringing.borrow_mut();
            let before = ringing.len();
            ringing.retain(|(_, started)| now.saturating_sub(*started) < RING_TIMEOUT_SECS);
            ringing_changed |= ringing.len() != before;
            for ring in evaluation.rings {
                let Some(occurrence) = schedule.occurrence(&ring.key) else {
                    continue;
                };
                let id = ring.key.to_string();
                ringing.retain(|(alarm, _)| alarm.id != id);
                ringing.push((
                    RingingAlarm {
                        id,
                        label: occurrence.event.display_title().to_string(),
                        time: occurrence.event.at.short(),
                        note: occurrence.event.note.clone(),
                    },
                    now,
                ));
                ringing_changed = true;
            }
        }
        if ringing_changed {
            self.announce_ringing();
        }
        self.refresh_windows();
        self.schedule_next_check(now, &tz);
    }

    fn schedule_next_check(&self, now: u64, tz: &TimeZone) {
        let mut wait = MAX_CHECK_INTERVAL_SECS;
        let next = self
            .schedule
            .borrow()
            .next_ring(&self.state.borrow(), now, tz);
        if let Some((next, _)) = next {
            wait = wait.min(next.saturating_sub(now));
        }
        for (_, started) in self.ringing.borrow().iter() {
            wait = wait.min((started + RING_TIMEOUT_SECS).saturating_sub(now));
        }
        let weak = self.weak_self.clone();
        self.timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(wait.max(1)),
            move || {
                if let Some(center) = weak.upgrade() {
                    center.check();
                }
            },
        );
    }

    fn save_state(&self) {
        if let Some(profile) = &self.profile
            && let Err(err) = save_ring_state(profile, &self.state.borrow())
        {
            eprintln!("nitium: cannot save the alarm state: {err}");
        }
    }

    fn announce_ringing(&self) {
        let control = AlarmControl {
            center: self.weak_self.clone(),
        };
        (self.announce)(&self.ringing_alarms(), &control);
    }

    fn refresh_windows(&self) {
        let windows: Vec<Rc<BrowserApp>> = {
            let mut list = self.windows.borrow_mut();
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(Weak::upgrade).collect()
        };
        for window in windows {
            window.sync_schedule_ui();
        }
    }

    /// Writes a change to the day files, then reads them again and re-evaluates (which also
    /// refreshes the windows and reschedules the next check). Without a profile nothing is
    /// kept, and nothing changes.
    fn write(&self, change: impl FnOnce(&Profile, u64) -> io::Result<()>) -> io::Result<()> {
        let Some(profile) = &self.profile else {
            return Ok(());
        };
        let result = change(profile, unix_now());
        self.check();
        result
    }

    /// The id an event is saved under: its own, or a new one for an event written by hand
    /// without one (its id then is only a stand-in made from its time).
    fn saved_id(&self, id: &str, now: u64) -> String {
        if id.is_empty() || id.starts_with('_') {
            let schedule = self.schedule.borrow();
            generate_id(now, |candidate| schedule.has_id(candidate))
        } else {
            id.to_string()
        }
    }

    /// Saves an edited or new event where it now belongs: on its day, or with the recurring
    /// events. An event that moves is written to its new place before it leaves its old one,
    /// so a failure leaves it twice rather than nowhere.
    pub(crate) fn save_event(&self, edit: EventEdit) -> io::Result<()> {
        let EventEdit {
            origin,
            date,
            mut event,
            repeat,
        } = edit;
        self.write(|profile, now| {
            event.id = self.saved_id(origin.as_ref().map_or("", Origin::id), now);
            let old_id = origin.as_ref().map(|o| o.id().to_string());
            let same_place = match &origin {
                Some(Origin::Day(old_date, _)) => repeat.is_empty() && *old_date == date,
                Some(Origin::Recurring(_)) => !repeat.is_empty(),
                None => false,
            };
            let put = |file: &mut nitium_store::days::EventFile| {
                if same_place && let Some(old) = &old_id {
                    file.remove_event(old);
                }
                file.put_event(&event, repeat);
            };
            if repeat.is_empty() {
                edit_day(profile, date, put)?;
            } else {
                edit_recurring(profile, put)?;
            }
            match (&origin, same_place) {
                (Some(Origin::Day(old_date, old)), false) => edit_day(profile, *old_date, |f| {
                    f.remove_event(old);
                }),
                (Some(Origin::Recurring(old)), false) => edit_recurring(profile, |f| {
                    f.remove_event(old);
                }),
                _ => Ok(()),
            }
        })
    }

    /// Switches the alarm of the event behind `key` on (at its start, unless it has one) or off.
    /// For a recurring event that is every occurrence.
    pub(crate) fn set_alarm(&self, key: &str, on: bool) {
        let Some(key) = OccurrenceKey::parse(key) else {
            return;
        };
        let found = self
            .schedule
            .borrow()
            .occurrence(&key)
            .map(|o| (o.event.clone(), o.repeat));
        let Some((event, repeat)) = found else {
            return;
        };
        let origin = match repeat {
            Some(_) => Origin::Recurring(event.id.clone()),
            None => Origin::Day(key.date, event.id.clone()),
        };
        self.set_event_alarm(origin, event, repeat.unwrap_or_default(), key.date, on);
    }

    /// Switches the alarm of the recurring event `id` on or off.
    pub(crate) fn set_recurring_alarm(&self, id: &str, on: bool) {
        let found = self
            .schedule
            .borrow()
            .recurring(id)
            .map(|r| (r.event.clone(), r.repeat));
        if let Some((event, repeat)) = found {
            let today = date_at(unix_now(), &local_time_zone()).unwrap_or(Date::MIN);
            self.set_event_alarm(Origin::Recurring(id.to_string()), event, repeat, today, on);
        }
    }

    fn set_event_alarm(
        &self,
        origin: Origin,
        mut event: Event,
        repeat: Weekdays,
        date: Date,
        on: bool,
    ) {
        event.alarm = if on {
            Some(event.alarm.unwrap_or(Lead::AT_START))
        } else {
            None
        };
        self.report(self.save_event(EventEdit {
            origin: Some(origin),
            date,
            event,
            repeat,
        }));
    }

    /// Deletes the event behind `key`, or for a recurring event, skips it on that day.
    pub(crate) fn delete_occurrence(&self, key: &str) {
        let Some(key) = OccurrenceKey::parse(key) else {
            return;
        };
        let recurring = self
            .schedule
            .borrow()
            .occurrence(&key)
            .map(|o| o.is_recurring());
        let Some(recurring) = recurring else {
            return;
        };
        self.silence(&key.to_string());
        self.report(self.write(|profile, _| {
            edit_day(profile, key.date, |file| {
                if recurring {
                    file.set_skip(&key.id, true);
                } else {
                    file.remove_event(&key.id);
                }
            })
        }));
    }

    /// Deletes the recurring event `id` (every day it was on).
    pub(crate) fn delete_recurring(&self, id: &str) {
        self.report(self.write(|profile, _| {
            edit_recurring(profile, |file| {
                file.remove_event(id);
            })
        }));
    }

    fn report(&self, result: io::Result<()>) {
        if let Err(err) = result {
            eprintln!("nitium: cannot save the schedule: {err}");
        }
    }

    /// Stops a ringing alarm.
    pub(crate) fn stop(&self, id: &str) {
        self.silence(id);
        self.refresh_windows();
    }

    /// Stops a ringing alarm and rings it again after the snooze interval.
    pub(crate) fn snooze(&self, id: &str) {
        self.silence(id);
        if let Some(key) = OccurrenceKey::parse(id) {
            self.state.borrow_mut().snooze(key, unix_now());
            self.save_state();
        }
        self.check();
    }

    fn silence(&self, id: &str) {
        let removed = {
            let mut ringing = self.ringing.borrow_mut();
            let before = ringing.len();
            ringing.retain(|(alarm, _)| alarm.id != id);
            ringing.len() != before
        };
        if removed {
            self.announce_ringing();
        }
    }
}

impl BrowserApp {
    /// Mirrors the shared schedule and ringing alarms into this window's `ScheduleLogic`.
    pub(super) fn sync_schedule_ui(&self) {
        let Some(ui) = self.schedule_ui() else {
            return;
        };
        let now = unix_now();
        let tz = local_time_zone();
        let Some(today) = date_at(now, &tz) else {
            return;
        };
        let center = &self.schedule;
        let schedule = center.schedule();
        let mut days = Vec::with_capacity(DAYS_SHOWN);
        let mut date = today;
        for _ in 0..DAYS_SHOWN {
            let events: Vec<EventItem> = schedule
                .occurrences_on(date)
                .into_iter()
                .map(|occurrence| {
                    let key = occurrence.key();
                    let event = occurrence.event;
                    EventItem {
                        key: key.to_string().into(),
                        time: event.time_range().into(),
                        title: event.display_title().into(),
                        note_preview: event.note_preview().into(),
                        alarm: event.alarm.is_some(),
                        alarm_label: event.alarm.map(Lead::label).unwrap_or_default().into(),
                        recurring: occurrence.is_recurring(),
                        past: occurrence.start(&tz).is_some_and(|start| start <= now),
                        snoozed: center.is_snoozed(&key),
                    }
                })
                .collect();
            days.push(ScheduleDay {
                date: date.to_string().into(),
                label: day_label(date, today).into(),
                events: ModelRc::new(VecModel::from(events)),
            });
            let Ok(next) = date.tomorrow() else { break };
            date = next;
        }
        let mut recurring: Vec<RecurringItem> = schedule
            .recurring
            .iter()
            .map(|r| RecurringItem {
                id: r.event.id.as_str().into(),
                time: r.event.time_range().into(),
                title: r.event.display_title().into(),
                repeat_summary: r.repeat.summary().into(),
                note_preview: r.event.note_preview().into(),
                alarm: r.event.alarm.is_some(),
                alarm_label: r.event.alarm.map(Lead::label).unwrap_or_default().into(),
            })
            .collect();
        recurring.sort_by(|a, b| a.time.cmp(&b.time).then_with(|| a.id.cmp(&b.id)));
        let next = schedule
            .next_ring(&center.state.borrow(), now, &tz)
            .map(|(at, key)| {
                let title = schedule
                    .occurrence(&key)
                    .map(|o| o.event.display_title().to_string())
                    .unwrap_or_default();
                format!(
                    "{} · {} · {title}",
                    format_ring_day(at, now, &tz),
                    format_countdown(at, now)
                )
            })
            .unwrap_or_default();
        drop(schedule);
        let ringing: Vec<RingingAlarmItem> = center
            .ringing_alarms()
            .into_iter()
            .map(|alarm| RingingAlarmItem {
                id: alarm.id.into(),
                label: alarm.label.into(),
                time: alarm.time.into(),
                note: alarm.note.into(),
            })
            .collect();
        ui.set_days(ModelRc::new(VecModel::from(days)));
        ui.set_recurring(ModelRc::new(VecModel::from(recurring)));
        ui.set_next_alarm(next.into());
        ui.set_ringing(ModelRc::new(VecModel::from(ringing)));
    }

    /// Closes this window's event editor.
    pub(super) fn reset_schedule_editor(&self) {
        if let Some(ui) = self.schedule_ui() {
            ui.set_editor_open(false);
        }
    }

    /// Opens the editor for a new event on `date` (`""` or unreadable: today), at the next
    /// whole hour today and at 09:00 on another day.
    pub(super) fn new_event(&self, date: &str) {
        let now = unix_now();
        let tz = local_time_zone();
        let today = date_at(now, &tz).unwrap_or(Date::MIN);
        let date = date.parse::<Date>().unwrap_or(today);
        let hour = match nitium_schedule::time_at(now, &tz) {
            Some(time) if date == today => time.hour() + 1,
            _ => 9,
        };
        let at = TimeOfDay::new(hour.min(23), 0).expect("valid time");
        self.open_event_editor(None, date, &Event::new("", at), Weekdays::NONE);
    }

    /// Opens the event behind `key`: for a recurring event, the recurring event itself.
    pub(super) fn edit_event(&self, key: &str) {
        let Some(key) = OccurrenceKey::parse(key) else {
            return;
        };
        let found = self
            .schedule
            .schedule()
            .occurrence(&key)
            .map(|o| (o.event.clone(), o.repeat));
        if let Some((event, repeat)) = found {
            let origin = match repeat {
                Some(_) => Origin::Recurring(event.id.clone()),
                None => Origin::Day(key.date, event.id.clone()),
            };
            self.open_event_editor(Some(origin), key.date, &event, repeat.unwrap_or_default());
        }
    }

    pub(super) fn edit_recurring(&self, id: &str) {
        let found = self
            .schedule
            .schedule()
            .recurring(id)
            .map(|r| (r.event.clone(), r.repeat));
        if let Some((event, repeat)) = found {
            let today = date_at(unix_now(), &local_time_zone()).unwrap_or(Date::MIN);
            self.open_event_editor(
                Some(Origin::Recurring(id.to_string())),
                today,
                &event,
                repeat,
            );
        }
    }

    fn open_event_editor(
        &self,
        origin: Option<Origin>,
        date: Date,
        event: &Event,
        repeat: Weekdays,
    ) {
        let Some(ui) = self.schedule_ui() else {
            return;
        };
        ui.set_editor_key(origin.as_ref().map(Origin::key).unwrap_or_default().into());
        ui.set_editor_year(i32::from(date.year()));
        ui.set_editor_month(i32::from(date.month()));
        ui.set_editor_day(i32::from(date.day()));
        ui.set_editor_hour(i32::from(event.at.hour()));
        ui.set_editor_minute(i32::from(event.at.minute()));
        let until = event.until.unwrap_or_else(|| {
            TimeOfDay::new((event.at.hour() + 1).min(23), event.at.minute()).expect("valid time")
        });
        ui.set_editor_has_until(event.until.is_some());
        ui.set_editor_until_hour(i32::from(until.hour()));
        ui.set_editor_until_minute(i32::from(until.minute()));
        ui.set_editor_title(event.title.as_str().into());
        ui.set_editor_note(event.note.as_str().into());
        ui.set_editor_alarm(event.alarm.is_some());
        let lead = event.alarm.unwrap_or_default();
        ui.set_editor_lead(secs_i32(lead.secs()));
        ui.set_lead_options(ModelRc::new(VecModel::from(lead_options(lead))));
        set_editor_days(&ui, repeat);
        ui.set_editor_error("".into());
        ui.set_editor_open(true);
    }

    pub(super) fn toggle_editor_day(&self, index: i32) {
        let Some(ui) = self.schedule_ui() else {
            return;
        };
        let Some(day) = usize::try_from(index).ok().and_then(Day::from_index) else {
            return;
        };
        let days = editor_days(&ui);
        set_editor_days(&ui, days.with(day, !days.contains(day)));
    }

    pub(super) fn set_editor_days_preset(&self, preset: &str) {
        let Some(ui) = self.schedule_ui() else {
            return;
        };
        let days = match preset {
            "weekdays" => Weekdays::WORKDAYS,
            "weekends" => Weekdays::WEEKEND,
            "every-day" => Weekdays::EVERY_DAY,
            _ => Weekdays::NONE,
        };
        set_editor_days(&ui, days);
    }

    pub(super) fn save_event(&self) {
        let Some(ui) = self.schedule_ui() else {
            return;
        };
        let time = |hour: i32, minute: i32| {
            TimeOfDay::new(hour.clamp(0, 23) as u8, minute.clamp(0, 59) as u8)
        };
        let (Some(at), Some(until)) = (
            time(ui.get_editor_hour(), ui.get_editor_minute()),
            time(ui.get_editor_until_hour(), ui.get_editor_until_minute()),
        ) else {
            return;
        };
        let Ok(date) = Date::new(
            ui.get_editor_year() as i16,
            ui.get_editor_month() as i8,
            ui.get_editor_day() as i8,
        ) else {
            ui.set_editor_error("That date does not exist.".into());
            return;
        };
        let origin = Origin::parse(ui.get_editor_key().as_str());
        let event = Event {
            id: origin
                .as_ref()
                .map(|o| o.id().to_string())
                .unwrap_or_default(),
            at,
            until: (ui.get_editor_has_until() && until > at).then_some(until),
            title: ui.get_editor_title().trim().to_string(),
            alarm: ui
                .get_editor_alarm()
                .then(|| Lead::from_secs(u64::try_from(ui.get_editor_lead()).unwrap_or(0))),
            note: ui.get_editor_note().trim_end().to_string(),
        };
        let edit = EventEdit {
            origin,
            date,
            event,
            repeat: editor_days(&ui),
        };
        match self.schedule.save_event(edit) {
            Ok(()) => ui.set_editor_open(false),
            Err(err) => ui.set_editor_error(format!("Cannot save: {err}").into()),
        }
    }

    pub(super) fn cancel_event_edit(&self) {
        self.reset_schedule_editor();
    }
}

/// `"Today · Fri 12/18"`, `"Tomorrow · Sat 12/19"`, `"Mon 12/21"`.
fn day_label(date: Date, today: Date) -> String {
    let month_day = format!("{:02}/{:02}", date.month(), date.day());
    let weekday = Day::of(date).short_label();
    match format_day(date, today) {
        relative if relative == weekday => format!("{weekday} {month_day}"),
        relative => format!("{relative} · {weekday} {month_day}"),
    }
}

/// The leads the editor offers, with `current` among them when it is not one of them (a lead
/// written by hand, such as `2d`).
fn lead_options(current: Lead) -> Vec<LeadOption> {
    let mut secs: Vec<u64> = LEADS.to_vec();
    if !secs.contains(&current.secs()) {
        secs.push(current.secs());
        secs.sort_unstable();
    }
    secs.into_iter()
        .map(|secs| {
            let lead = Lead::from_secs(secs);
            LeadOption {
                secs: secs_i32(secs),
                label: if secs == 0 {
                    "At start".into()
                } else {
                    lead.to_string().into()
                },
            }
        })
        .collect()
}

fn secs_i32(secs: u64) -> i32 {
    i32::try_from(secs).unwrap_or(i32::MAX)
}

fn editor_days(ui: &crate::ScheduleLogic<'_>) -> Weekdays {
    let model = ui.get_editor_days();
    Weekdays::from_days(
        Day::ALL
            .into_iter()
            .filter(|day| model.row_data(day.index()).unwrap_or(false)),
    )
}

fn set_editor_days(ui: &crate::ScheduleLogic<'_>, days: Weekdays) {
    let flags: Vec<bool> = Day::ALL.into_iter().map(|day| days.contains(day)).collect();
    ui.set_editor_days(ModelRc::new(VecModel::from(flags)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_editor_key_names_a_day_or_the_recurring_events() {
        let day = Origin::Day(Date::constant(2026, 12, 18), "a1".into());
        assert_eq!(day.key(), "2026-12-18/a1");
        assert_eq!(Origin::parse(&day.key()), Some(day));
        let recurring = Origin::Recurring("gym".into());
        assert_eq!(recurring.key(), "recurring/gym");
        assert_eq!(Origin::parse(&recurring.key()), Some(recurring));
        assert_eq!(Origin::parse(""), None);
        assert_eq!(Origin::parse("recurring/"), None);
    }

    #[test]
    fn a_day_is_labelled_relative_to_today() {
        let today = Date::constant(2026, 12, 18);
        assert_eq!(day_label(today, today), "Today · Fri 12/18");
        assert_eq!(
            day_label(Date::constant(2026, 12, 19), today),
            "Tomorrow · Sat 12/19"
        );
        assert_eq!(day_label(Date::constant(2026, 12, 21), today), "Mon 12/21");
    }

    #[test]
    fn a_hand_written_lead_joins_the_offered_ones() {
        let labels = |lead| {
            lead_options(lead)
                .into_iter()
                .map(|o| o.label.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(Lead::AT_START),
            ["At start", "5m", "10m", "15m", "30m", "1h"]
        );
        assert_eq!(
            labels(Lead::parse("2d").unwrap()),
            ["At start", "5m", "10m", "15m", "30m", "1h", "2d"]
        );
    }
}
