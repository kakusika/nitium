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
    tz.to_ambiguous_timestamp(dt)
        .compatible()
        .unwrap()
        .as_second() as u64
}

fn hm(h: u8, m: u8) -> TimeOfDay {
    TimeOfDay::new(h, m).unwrap()
}

fn day(y: i16, m: i8, d: i8) -> Date {
    jiff::civil::date(y, m, d)
}

fn event(id: &str, at: TimeOfDay, alarm: Option<Lead>) -> Event {
    Event {
        alarm,
        ..Event::new(id, at)
    }
}

fn plan(date: Date, events: Vec<Event>, skips: &[&str]) -> DayPlan {
    DayPlan {
        date,
        events,
        skips: skips.iter().map(|s| s.to_string()).collect(),
    }
}

fn schedule(recurring: Vec<Recurring>, days: Vec<DayPlan>) -> Schedule {
    Schedule {
        recurring,
        days: days.into_iter().map(|plan| (plan.date, plan)).collect(),
    }
}

fn key(date: Date, id: &str) -> OccurrenceKey {
    OccurrenceKey::new(date, id)
}

#[test]
fn a_time_and_a_lead_are_written_as_tomet_writes_them() {
    assert_eq!(TimeOfDay::parse("07:05"), Some(hm(7, 5)));
    assert_eq!(
        TimeOfDay::parse(" 23:59:30 "),
        TimeOfDay::with_second(23, 59, 30)
    );
    for text in ["7:05", "24:00", "07:5", "0700", ""] {
        assert_eq!(TimeOfDay::parse(text), None, "{text}");
    }
    assert_eq!(hm(7, 5).to_string(), "07:05");
    assert_eq!(
        TimeOfDay::with_second(7, 5, 9).unwrap().to_string(),
        "07:05:09"
    );
    assert_eq!(TimeOfDay::with_second(7, 5, 9).unwrap().short(), "07:05");

    assert_eq!(Lead::parse("0m"), Some(Lead::AT_START));
    assert_eq!(Lead::parse("1h30m"), Some(Lead::from_secs(5400)));
    assert_eq!(Lead::parse("30m1h"), None);
    assert_eq!(Lead::AT_START.to_string(), "0m");
    assert_eq!(Lead::from_secs(600).to_string(), "10m");
    assert_eq!(Lead::from_secs(5400).label(), "1h30m before");
    assert_eq!(Lead::AT_START.label(), "At start");
}

#[test]
fn weekdays_tokens_and_summary() {
    assert_eq!(Weekdays::NONE.summary(), "Never");
    assert_eq!(Weekdays::WORKDAYS.summary(), "Weekdays");
    assert_eq!(Weekdays::WEEKEND.summary(), "Weekends");
    assert_eq!(Weekdays::EVERY_DAY.summary(), "Every day");
    let set = Weekdays::from_days([Day::Monday, Day::Wednesday, Day::Friday]);
    assert_eq!(set.summary(), "Mon, Wed, Fri");
    assert!(!set.with(Day::Monday, false).contains(Day::Monday));
    for day in Day::ALL {
        assert_eq!(Day::from_token(day.token()), Some(day));
    }
    assert_eq!(Day::of(day(2026, 12, 18)), Day::Friday);
}

#[test]
fn an_occurrence_key_is_the_date_and_the_id() {
    let k = key(day(2026, 12, 18), "20261218-070000-a3f1");
    assert_eq!(k.to_string(), "2026-12-18/20261218-070000-a3f1");
    assert_eq!(OccurrenceKey::parse(&k.to_string()), Some(k));
    for text in ["2026-12-18", "2026-12-18/", "2026-13-01/a", "x/a"] {
        assert_eq!(OccurrenceKey::parse(text), None, "{text}");
    }
}

#[test]
fn a_day_has_its_own_events_and_the_recurring_ones_it_does_not_skip() {
    let gym = Recurring {
        event: event("gym", hm(6, 30), None),
        repeat: Weekdays::from_days([Day::Monday, Day::Friday]),
    };
    let s = schedule(
        vec![gym],
        vec![
            plan(day(2026, 12, 18), vec![event("wake", hm(7, 0), None)], &[]),
            plan(day(2026, 12, 21), vec![], &["gym"]),
        ],
    );
    let ids = |date| {
        s.occurrences_on(date)
            .iter()
            .map(|o| (o.event.id.as_str(), o.is_recurring()))
            .collect::<Vec<_>>()
    };
    // Friday: the recurring event first (06:30), then the day's own.
    assert_eq!(ids(day(2026, 12, 18)), [("gym", true), ("wake", false)]);
    // Saturday: nothing. Monday: skipped.
    assert!(ids(day(2026, 12, 19)).is_empty());
    assert!(ids(day(2026, 12, 21)).is_empty());
    assert_eq!(ids(day(2026, 12, 25)), [("gym", true)]);
    assert!(s.occurrence(&key(day(2026, 12, 21), "gym")).is_none());
    assert!(s.has_id("gym") && s.has_id("wake") && !s.has_id("x"));
}

#[test]
fn an_alarm_rings_its_lead_before_the_start() {
    let tz = tokyo();
    let s = schedule(
        vec![],
        vec![plan(
            day(2026, 12, 18),
            vec![
                event("mtg", hm(13, 0), Some(Lead::from_secs(600))),
                event("quiet", hm(12, 0), None),
            ],
            &[],
        )],
    );
    let o = s.occurrence(&key(day(2026, 12, 18), "mtg")).unwrap();
    assert_eq!(o.start(&tz), Some(local(&tz, 2026, 12, 18, 13, 0)));
    assert_eq!(o.ring_at(&tz), Some(local(&tz, 2026, 12, 18, 12, 50)));
    let quiet = s.occurrence(&key(day(2026, 12, 18), "quiet")).unwrap();
    assert_eq!(quiet.ring_at(&tz), None);

    let mut state = RingState::new(local(&tz, 2026, 12, 18, 12, 0));
    let due = local(&tz, 2026, 12, 18, 12, 50);
    assert_eq!(
        evaluate(&s, &mut state, due - 1, &tz),
        Evaluation::default()
    );
    let eval = evaluate(&s, &mut state, due + 3, &tz);
    assert!(eval.changed);
    assert_eq!(
        eval.rings,
        [Ring {
            key: key(day(2026, 12, 18), "mtg"),
            due_at: due
        }]
    );
    // Handled once.
    assert!(evaluate(&s, &mut state, due + 60, &tz).rings.is_empty());
}

#[test]
fn a_lead_of_days_rings_on_an_earlier_day() {
    let tz = tokyo();
    let s = schedule(
        vec![],
        vec![plan(
            day(2026, 12, 25),
            vec![event("trip", hm(9, 0), Some(Lead::parse("2d").unwrap()))],
            &[],
        )],
    );
    let state = RingState::new(local(&tz, 2026, 12, 18, 0, 0));
    assert_eq!(
        s.next_ring(&state, state.checked, &tz),
        Some((
            local(&tz, 2026, 12, 23, 9, 0),
            key(day(2026, 12, 25), "trip")
        ))
    );
    let mut state = RingState::new(local(&tz, 2026, 12, 23, 8, 59));
    let eval = evaluate(&s, &mut state, local(&tz, 2026, 12, 23, 9, 0), &tz);
    assert_eq!(eval.rings.len(), 1);
}

#[test]
fn a_recurring_alarm_rings_on_its_days_only() {
    let tz = tokyo();
    let s = schedule(
        vec![Recurring {
            event: event("wake", hm(7, 0), Some(Lead::AT_START)),
            repeat: Weekdays::WORKDAYS,
        }],
        vec![],
    );
    // Friday 08:00 → next is Monday 2026-12-21 07:00.
    let state = RingState::new(local(&tz, 2026, 12, 18, 8, 0));
    assert_eq!(
        s.next_ring(&state, state.checked, &tz),
        Some((
            local(&tz, 2026, 12, 21, 7, 0),
            key(day(2026, 12, 21), "wake")
        ))
    );
}

#[test]
fn daylight_saving_gap_and_overlap() {
    let tz = new_york();
    let s = schedule(
        vec![Recurring {
            event: event("daily", hm(7, 0), Some(Lead::AT_START)),
            repeat: Weekdays::EVERY_DAY,
        }],
        vec![
            // 02:30 does not exist on 2026-03-08 (02:00 → 03:00): it is 03:30 EDT.
            plan(
                day(2026, 3, 8),
                vec![event("gap", hm(2, 30), Some(Lead::AT_START))],
                &[],
            ),
            // 01:30 occurs twice on 2026-11-01: the first (EDT) one.
            plan(
                day(2026, 11, 1),
                vec![event("twice", hm(1, 30), Some(Lead::AT_START))],
                &[],
            ),
        ],
    );
    let start = |date, id| s.occurrence(&key(date, id)).unwrap().start(&tz).unwrap();
    assert_eq!(start(day(2026, 3, 8), "gap"), local(&tz, 2026, 3, 8, 3, 30));
    assert_eq!(
        start(day(2026, 11, 1), "twice"),
        local(&tz, 2026, 11, 1, 0, 0) + 90 * 60
    );
    // Daily 07:00 keeps its wall-clock time across the change.
    assert_eq!(
        start(day(2026, 3, 8), "daily") - start(day(2026, 3, 7), "daily"),
        23 * 3600
    );
}

#[test]
fn a_snooze_rings_again_and_is_dropped_with_its_event() {
    let tz = tokyo();
    let date = day(2026, 12, 18);
    let s = schedule(
        vec![],
        vec![plan(
            date,
            vec![event("a", hm(7, 0), Some(Lead::AT_START))],
            &[],
        )],
    );
    let due = local(&tz, 2026, 12, 18, 7, 0);
    let mut state = RingState::new(due - 60);
    assert_eq!(evaluate(&s, &mut state, due, &tz).rings.len(), 1);

    state.snooze(key(date, "a"), due + 30);
    let again = due + 30 + SNOOZE_SECS;
    assert_eq!(
        s.next_ring(&state, due + 30, &tz),
        Some((again, key(date, "a")))
    );
    let eval = evaluate(&s, &mut state, again, &tz);
    assert_eq!(
        eval.rings,
        [Ring {
            key: key(date, "a"),
            due_at: again
        }]
    );
    assert!(state.snoozed.is_empty());
    assert_eq!(s.next_ring(&state, again, &tz), None);

    // The event is deleted while snoozed: the snooze goes quietly.
    state.snooze(key(date, "a"), again);
    let empty = Schedule::default();
    let eval = evaluate(&empty, &mut state, again + SNOOZE_SECS, &tz);
    assert!(eval.changed);
    assert!(eval.rings.is_empty());
    assert!(state.snoozed.is_empty());
}

#[test]
fn late_occurrences_ring_within_grace_and_are_passed_over_after() {
    let tz = tokyo();
    let s = schedule(
        vec![Recurring {
            event: event("daily", hm(7, 0), Some(Lead::AT_START)),
            repeat: Weekdays::EVERY_DAY,
        }],
        vec![],
    );
    let due = local(&tz, 2026, 12, 18, 7, 0);

    let mut state = RingState::new(due - 3600);
    assert_eq!(
        evaluate(&s, &mut state, due + LATE_GRACE_SECS, &tz)
            .rings
            .len(),
        1
    );

    // Woken up days later (or Nitium was not running): nothing rings, nothing needs saving, and
    // the next occurrence is the coming one.
    let mut state = RingState::new(due - 3600);
    let now = local(&tz, 2026, 12, 21, 9, 0);
    let eval = evaluate(&s, &mut state, now, &tz);
    assert!(!eval.changed);
    assert!(eval.rings.is_empty());
    assert_eq!(state.checked, now);
    assert_eq!(
        s.next_ring(&state, now, &tz),
        Some((
            local(&tz, 2026, 12, 22, 7, 0),
            key(day(2026, 12, 22), "daily")
        ))
    );
}

#[test]
fn an_event_added_for_the_past_does_not_ring_and_one_moved_ahead_does() {
    let tz = tokyo();
    let date = day(2026, 12, 18);
    let now = local(&tz, 2026, 12, 18, 9, 0);
    let mut state = RingState::new(now);
    let past = schedule(
        vec![],
        vec![plan(
            date,
            vec![event("a", hm(8, 55), Some(Lead::AT_START))],
            &[],
        )],
    );
    assert!(evaluate(&past, &mut state, now + 5, &tz).rings.is_empty());
    let ahead = schedule(
        vec![],
        vec![plan(
            date,
            vec![event("a", hm(9, 1), Some(Lead::AT_START))],
            &[],
        )],
    );
    assert_eq!(evaluate(&ahead, &mut state, now + 60, &tz).rings.len(), 1);
}

#[test]
fn a_clock_set_back_moves_checked_back() {
    let tz = tokyo();
    let date = day(2026, 12, 18);
    let s = schedule(
        vec![],
        vec![plan(
            date,
            vec![event("a", hm(9, 0), Some(Lead::AT_START))],
            &[],
        )],
    );
    let mut state = RingState::new(local(&tz, 2026, 12, 18, 10, 0));
    let back = local(&tz, 2026, 12, 18, 8, 0);
    let eval = evaluate(&s, &mut state, back, &tz);
    assert!(eval.rings.is_empty());
    assert_eq!(state.checked, back);
    assert_eq!(
        evaluate(&s, &mut state, local(&tz, 2026, 12, 18, 9, 0), &tz)
            .rings
            .len(),
        1
    );
}

#[test]
fn day_ring_and_countdown_labels() {
    let tz = tokyo();
    let now = local(&tz, 2026, 12, 18, 22, 0); // Friday
    assert_eq!(
        format_ring_day(local(&tz, 2026, 12, 18, 23, 0), now, &tz),
        "Today 23:00"
    );
    assert_eq!(
        format_ring_day(local(&tz, 2026, 12, 19, 7, 0), now, &tz),
        "Tomorrow 07:00"
    );
    assert_eq!(
        format_ring_day(local(&tz, 2026, 12, 21, 7, 0), now, &tz),
        "Mon 07:00"
    );
    assert_eq!(
        format_day(day(2026, 12, 17), day(2026, 12, 18)),
        "Yesterday"
    );
    assert_eq!(format_day(day(2027, 1, 4), day(2026, 12, 18)), "2027-01-04");
    assert_eq!(format_countdown(now + 45 * 60, now), "in 45m");
    assert_eq!(
        format_countdown(now + 7 * 3600 + 12 * 60 - 30, now),
        "in 7h 12m"
    );
    assert_eq!(
        format_countdown(now + 2 * 86400 + 3 * 3600, now),
        "in 2d 3h"
    );
}

#[test]
fn an_event_shows_its_time_range_and_title() {
    let mut e = Event::new("a", hm(13, 0));
    assert_eq!(e.display_title(), "Event");
    assert_eq!(e.time_range(), "13:00");
    e.until = Some(hm(14, 30));
    e.title = " 打ち合わせ ".into();
    assert_eq!(e.time_range(), "13:00–14:30");
    assert_eq!(e.display_title(), "打ち合わせ");
}
