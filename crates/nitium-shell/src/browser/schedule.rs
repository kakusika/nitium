//! Schedule page (`nitium://schedule`): alarms, the alarm editor, and ringing alarms.
//!
//! One [`AlarmCenter`] per process owns the alarms, decides when they ring and keeps every
//! window's `ScheduleLogic` in sync. Sound and OS notifications are the host's job: it is
//! handed the full set of ringing alarms whenever that set changes
//! ([`BrowserHost::on_alarms_ringing`](super::BrowserHost::on_alarms_ringing)).

use std::cell::{Ref, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use nitium_core::id::generate_id;
use nitium_core::unix_now;
use nitium_schedule::{
    Alarm, Alarms, Day, RING_TIMEOUT_SECS, TimeOfDay, TimeZone, Weekdays, format_countdown,
    format_ring_day, local_time_zone,
};
use nitium_store::alarms::{load_alarms, save_alarms};
use nitium_store::profile::Profile;
use slint::{Model, ModelRc, VecModel};

use crate::{AlarmItem, RingingAlarmItem};

use super::BrowserApp;

/// Longest wait between two checks, so suspend/resume and wall-clock changes are noticed and
/// the "in 7h 12m" countdowns stay fresh.
const MAX_CHECK_INTERVAL_SECS: u64 = 30;

/// An alarm that is ringing right now, as handed to the host for sound and notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingingAlarm {
    pub id: String,
    pub label: String,
    /// The alarm's time of day (`"07:00"`).
    pub time: String,
    /// The alarm's note (empty when it has none).
    pub note: String,
}

/// Receives every alarm ringing now whenever that set changes (empty: all stopped), with a
/// handle that stops or snoozes them from outside a window (an OS notification's buttons).
pub type AlarmsRingingFn = dyn Fn(&[RingingAlarm], &AlarmControl);

/// Stops or snoozes ringing alarms on behalf of the host, exactly like the in-app buttons.
/// Use it on the UI thread; it does nothing once the browser has shut down.
#[derive(Clone)]
pub struct AlarmControl {
    center: Weak<AlarmCenter>,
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

/// The process-wide alarm state shared by every window.
pub(crate) struct AlarmCenter {
    weak_self: Weak<AlarmCenter>,
    profile: Option<Profile>,
    alarms: RefCell<Alarms>,
    /// Ringing alarms with the instant (Unix seconds) each started ringing.
    ringing: RefCell<Vec<(RingingAlarm, u64)>>,
    timer: slint::Timer,
    windows: Rc<RefCell<Vec<Weak<BrowserApp>>>>,
    announce: Rc<AlarmsRingingFn>,
}

impl AlarmCenter {
    pub(crate) fn new(
        profile: Option<Profile>,
        windows: Rc<RefCell<Vec<Weak<BrowserApp>>>>,
        announce: Rc<AlarmsRingingFn>,
    ) -> Rc<Self> {
        let alarms = profile.as_ref().map(load_alarms).unwrap_or_default();
        Rc::new_cyclic(|weak| Self {
            weak_self: weak.clone(),
            profile,
            alarms: RefCell::new(alarms),
            ringing: RefCell::new(Vec::new()),
            timer: slint::Timer::default(),
            windows,
            announce,
        })
    }

    /// Runs the first check (consuming occurrences that passed while Nitium was closed) and
    /// keeps checking from then on.
    pub(crate) fn start(&self) {
        self.check();
    }

    pub(crate) fn alarms(&self) -> Ref<'_, Alarms> {
        self.alarms.borrow()
    }

    fn ringing_alarms(&self) -> Vec<RingingAlarm> {
        self.ringing.borrow().iter().map(|(alarm, _)| alarm.clone()).collect()
    }

    /// Rings every alarm that came due, stops alarms that rang too long, saves, refreshes all
    /// windows and schedules the next check.
    fn check(&self) {
        let now = unix_now();
        let tz = local_time_zone();
        let evaluation = self.alarms.borrow_mut().evaluate(now, &tz);
        if evaluation.changed {
            self.save();
        }

        let mut ringing_changed = false;
        {
            let alarms = self.alarms.borrow();
            let mut ringing = self.ringing.borrow_mut();
            let before = ringing.len();
            ringing.retain(|(_, started)| now.saturating_sub(*started) < RING_TIMEOUT_SECS);
            ringing_changed |= ringing.len() != before;
            for ring in evaluation.rings {
                let Some(alarm) = alarms.get(&ring.alarm_id) else {
                    continue;
                };
                ringing.retain(|(r, _)| r.id != alarm.id);
                ringing.push((
                    RingingAlarm {
                        id: alarm.id.clone(),
                        label: alarm.display_label().to_string(),
                        time: alarm.time.to_string(),
                        note: alarm.note.clone(),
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
        if let Some(next) = self.alarms.borrow().next_ring(tz) {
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

    fn save(&self) {
        if let Some(profile) = &self.profile
            && let Err(err) = save_alarms(profile, &self.alarms.borrow())
        {
            eprintln!("nitium: cannot save alarms: {err}");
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

    /// Applies a change to the alarms, saves it, and re-evaluates (which also refreshes the
    /// windows and reschedules the next check).
    fn mutate(&self, change: impl FnOnce(&mut Alarms, u64)) {
        change(&mut self.alarms.borrow_mut(), unix_now());
        self.save();
        self.check();
    }

    /// Creates an alarm (`id == None`) or edits an existing one. Either way it is switched on.
    pub(crate) fn upsert(
        &self,
        id: Option<&str>,
        label: &str,
        note: &str,
        time: TimeOfDay,
        repeat: Weekdays,
    ) {
        let label = label.trim().to_string();
        let note = note.trim_end().to_string();
        self.mutate(|alarms, now| match id.and_then(|id| alarms.get_mut(id)) {
            Some(alarm) => {
                alarm.label = label;
                alarm.note = note;
                alarm.reschedule(time, repeat, now);
            }
            None => {
                let id = generate_id(now, |candidate| alarms.contains(candidate));
                let mut alarm = Alarm::new(id, time, now);
                alarm.label = label;
                alarm.note = note;
                alarm.repeat = repeat;
                alarms.insert(alarm);
            }
        });
    }

    pub(crate) fn set_enabled(&self, id: &str, enabled: bool) {
        self.mutate(|alarms, now| {
            if let Some(alarm) = alarms.get_mut(id) {
                alarm.set_enabled(enabled, now);
            }
        });
    }

    pub(crate) fn delete(&self, id: &str) {
        self.silence(id);
        self.mutate(|alarms, _| {
            alarms.remove(id);
        });
    }

    /// Stops a ringing alarm.
    pub(crate) fn stop(&self, id: &str) {
        self.silence(id);
        self.refresh_windows();
    }

    /// Stops a ringing alarm and rings it again after the snooze interval.
    pub(crate) fn snooze(&self, id: &str) {
        self.silence(id);
        self.mutate(|alarms, now| {
            if let Some(alarm) = alarms.get_mut(id) {
                alarm.snooze(now);
            }
        });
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
    /// Mirrors the shared alarms and ringing alarms into this window's `ScheduleLogic`.
    pub(super) fn sync_schedule_ui(&self) {
        let Some(ui) = self.schedule_ui() else {
            return;
        };
        let now = unix_now();
        let tz = local_time_zone();
        let alarms = self.schedule.alarms();
        let items: Vec<AlarmItem> = alarms
            .sorted()
            .into_iter()
            .map(|alarm| AlarmItem {
                id: alarm.id.as_str().into(),
                label: alarm.display_label().into(),
                time: alarm.time.to_string().into(),
                repeat_summary: alarm.repeat.summary().into(),
                note_preview: alarm.note_preview().into(),
                enabled: alarm.enabled,
                snoozed: alarm.snoozed_until.is_some(),
                next_ring: alarm
                    .next_ring(&tz)
                    .map(|next| describe_ring(next, now, &tz))
                    .unwrap_or_default()
                    .into(),
            })
            .collect();
        let next = alarms
            .next_ring(&tz)
            .map(|next| describe_ring(next, now, &tz))
            .unwrap_or_default();
        drop(alarms);
        let ringing: Vec<RingingAlarmItem> = self
            .schedule
            .ringing_alarms()
            .into_iter()
            .map(|alarm| RingingAlarmItem {
                id: alarm.id.into(),
                label: alarm.label.into(),
                time: alarm.time.into(),
                note: alarm.note.into(),
            })
            .collect();
        ui.set_alarms(ModelRc::new(VecModel::from(items)));
        ui.set_next_alarm(next.into());
        ui.set_ringing(ModelRc::new(VecModel::from(ringing)));
    }

    /// Closes this window's alarm editor.
    pub(super) fn reset_schedule_editor(&self) {
        if let Some(ui) = self.schedule_ui() {
            ui.set_editor_open(false);
        }
    }

    pub(super) fn new_alarm(&self) {
        self.open_alarm_editor(
            "",
            "",
            "",
            TimeOfDay::new(7, 0).expect("valid time"),
            Weekdays::NONE,
        );
    }

    pub(super) fn edit_alarm(&self, id: &str) {
        let alarm = self.schedule.alarms().get(id).cloned();
        if let Some(alarm) = alarm {
            self.open_alarm_editor(&alarm.id, &alarm.label, &alarm.note, alarm.time, alarm.repeat);
        }
    }

    fn open_alarm_editor(
        &self,
        id: &str,
        label: &str,
        note: &str,
        time: TimeOfDay,
        repeat: Weekdays,
    ) {
        let Some(ui) = self.schedule_ui() else {
            return;
        };
        ui.set_editor_id(id.into());
        ui.set_editor_label(label.into());
        ui.set_editor_note(note.into());
        ui.set_editor_hour(f32::from(time.hour()));
        ui.set_editor_minute(f32::from(time.minute()));
        set_editor_days(&ui, repeat);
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

    pub(super) fn save_alarm(&self) {
        let Some(ui) = self.schedule_ui() else {
            return;
        };
        let hour = ui.get_editor_hour().round().clamp(0.0, 23.0) as u8;
        let minute = ui.get_editor_minute().round().clamp(0.0, 59.0) as u8;
        let Some(time) = TimeOfDay::new(hour, minute) else {
            return;
        };
        let id = ui.get_editor_id();
        let id = (!id.is_empty()).then_some(id.as_str());
        ui.set_editor_open(false);
        self.schedule.upsert(
            id,
            ui.get_editor_label().as_str(),
            ui.get_editor_note().as_str(),
            time,
            editor_days(&ui),
        );
    }

    pub(super) fn cancel_alarm_edit(&self) {
        self.reset_schedule_editor();
    }
}

/// `"Tomorrow 07:00 · in 9h 2m"`.
fn describe_ring(next: u64, now: u64, tz: &TimeZone) -> String {
    format!(
        "{} · {}",
        format_ring_day(next, now, tz),
        format_countdown(next, now)
    )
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
