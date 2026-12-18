use nitium_schedule::{Event, Lead, OccurrenceKey, TimeOfDay, Weekdays};

use super::*;
use crate::storage::test_util::scratch_dir;

fn date(y: i16, m: i8, d: i8) -> Date {
    Date::constant(y, m, d)
}

fn hm(h: u8, m: u8) -> TimeOfDay {
    TimeOfDay::new(h, m).unwrap()
}

fn wake() -> Event {
    Event {
        title: "起床".into(),
        alarm: Some(Lead::AT_START),
        note: "7:40 の電車に乗る。\n\n二段落目。".into(),
        ..Event::new("a1", hm(7, 0))
    }
}

fn meeting() -> Event {
    Event {
        until: Some(hm(14, 30)),
        title: "打ち合わせ".into(),
        alarm: Some(Lead::from_secs(600)),
        ..Event::new("b2", hm(13, 0))
    }
}

#[test]
fn a_day_is_written_one_event_per_block_with_its_note_as_a_pipe_run() {
    let mut file = EventFile::new_day(date(2026, 12, 18));
    file.set_skip("gym", true);
    file.put_event(&meeting(), Weekdays::NONE);
    file.put_event(&wake(), Weekdays::NONE);
    assert_eq!(
        file.to_tmt(),
        "::kind(nitium.day, version: 0.1.0)\n\
         ::meta(date: 2026-12-18)\n\
         \n\
         @event(07:00, title: 起床, alarm: 0m)#(a1)\n\
         | 7:40 の電車に乗る。\n\
         |\n\
         | 二段落目。\n\
         \n\
         @event(13:00, until: 14:30, title: 打ち合わせ, alarm: 10m)#(b2)\n\
         \n\
         @skip(gym)\n"
    );
}

#[test]
fn a_day_reads_back_as_written() {
    let profile = Profile::from_dir(scratch_dir("days-roundtrip"));
    let day = date(2026, 12, 18);
    edit_day(&profile, day, |file| {
        file.put_event(&wake(), Weekdays::NONE);
        file.put_event(&meeting(), Weekdays::NONE);
        file.set_skip("gym", true);
    })
    .unwrap();
    let schedule = load_schedule(&profile, day);
    let plan = schedule.day(day).expect("the day");
    assert_eq!(plan.events, [wake(), meeting()]);
    assert_eq!(plan.skips, ["gym"]);
    // Days before `from` are not read.
    assert!(load_schedule(&profile, date(2026, 12, 19)).days.is_empty());
}

#[test]
fn an_edit_keeps_what_the_person_wrote() {
    let profile = Profile::from_dir(scratch_dir("days-keep"));
    let day = date(2026, 12, 18);
    let header = "::kind(nitium.day, version: \"0.1.0\")\n::meta( date: 2026-12-18 )\n\n";
    let diary = "=[ 日記 ]\n\n今日は **晴れ**。\n";
    let meeting = "@event(13:00, title: 打ち合わせ)#(b2)\n\n";
    fs::create_dir_all(profile.days_dir()).unwrap();
    fs::write(profile.day_path(day), format!("{header}{meeting}{diary}")).unwrap();

    // Added in time order: before the meeting. Every other byte is as it was.
    edit_day(&profile, day, |file| {
        file.put_event(&wake(), Weekdays::NONE)
    })
    .unwrap();
    let wake_text =
        "@event(07:00, title: 起床, alarm: 0m)#(a1)\n| 7:40 の電車に乗る。\n|\n| 二段落目。\n\n";
    assert_eq!(
        fs::read_to_string(profile.day_path(day)).unwrap(),
        format!("{header}{wake_text}{meeting}{diary}")
    );

    // Moved later: after the meeting, still before the note.
    let late = Event {
        at: hm(18, 0),
        note: String::new(),
        ..wake()
    };
    edit_day(&profile, day, |file| file.put_event(&late, Weekdays::NONE)).unwrap();
    assert_eq!(
        fs::read_to_string(profile.day_path(day)).unwrap(),
        format!("{header}{meeting}@event(18:00, title: 起床, alarm: 0m)#(a1)\n\n{diary}")
    );

    // Removed: back to what the person wrote.
    edit_day(&profile, day, |file| assert!(file.remove_event("a1"))).unwrap();
    assert_eq!(
        fs::read_to_string(profile.day_path(day)).unwrap(),
        format!("{header}{meeting}{diary}")
    );
}

#[test]
fn the_last_block_goes_with_the_blank_lines_before_it() {
    let mut file = EventFile::new_day(date(2026, 12, 18));
    file.put_event(&meeting(), Weekdays::NONE);
    file.set_skip("gym", true);
    let with_skip = file.to_tmt();
    file.set_skip("gym", false);
    assert_eq!(
        file.to_tmt(),
        with_skip.strip_suffix("\n@skip(gym)\n").unwrap()
    );
    file.remove_event("b2");
    assert_eq!(
        file.to_tmt(),
        "::kind(nitium.day, version: 0.1.0)\n::meta(date: 2026-12-18)\n"
    );
    assert!(file.is_empty());
}

#[test]
fn a_day_left_with_nothing_is_removed() {
    let profile = Profile::from_dir(scratch_dir("days-empty"));
    let day = date(2026, 12, 18);
    edit_day(&profile, day, |file| {
        file.put_event(&wake(), Weekdays::NONE)
    })
    .unwrap();
    assert!(profile.day_path(day).exists());
    edit_day(&profile, day, |file| {
        file.remove_event("a1");
    })
    .unwrap();
    assert!(!profile.day_path(day).exists());
}

#[test]
fn recurring_events_carry_their_days() {
    let profile = Profile::from_dir(scratch_dir("days-recurring"));
    let gym = Event {
        title: "ジム".into(),
        alarm: Some(Lead::from_secs(300)),
        ..Event::new("gym", hm(6, 30))
    };
    let days = Weekdays::from_days([nitium_schedule::Day::Monday, nitium_schedule::Day::Friday]);
    edit_recurring(&profile, |file| file.put_event(&gym, days)).unwrap();
    let text = fs::read_to_string(profile.recurring_path()).unwrap();
    assert_eq!(
        text,
        "::kind(nitium.day, version: 0.1.0)\n\
         \n\
         @event(06:30, title: ジム, alarm: 5m, repeat: (mon, fri))#(gym)\n"
    );
    let schedule = load_schedule(&profile, date(2026, 12, 18));
    assert_eq!(schedule.recurring.len(), 1);
    assert_eq!(schedule.recurring[0].event, gym);
    assert_eq!(schedule.recurring[0].repeat, days);
}

#[test]
fn an_event_written_without_an_id_goes_by_its_time() {
    let file = EventFile::parse(
        Some(date(2026, 12, 18)),
        "::kind(nitium.day)\n\n@event(07:00)\n\n@event(07:00, at: 08:00)\n\n@event(at: 09:15)\n\n@event(nonsense)\n",
    )
    .unwrap();
    let ids: Vec<String> = file
        .plan()
        .unwrap()
        .events
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(ids, ["_0700", "_0700-2", "_0915"]);
    let mut file = file;
    assert!(file.remove_event("_0700-2"));
    assert_eq!(file.plan().unwrap().events.len(), 2);
}

#[test]
fn an_unreadable_day_is_not_overwritten() {
    let profile = Profile::from_dir(scratch_dir("days-unreadable"));
    let day = date(2026, 12, 18);
    fs::create_dir_all(profile.days_dir()).unwrap();
    fs::write(profile.day_path(day), "@event(07:00)[ unclosed\n").unwrap();
    assert!(
        edit_day(&profile, day, |file| file
            .put_event(&wake(), Weekdays::NONE))
        .is_err()
    );
    assert_eq!(
        fs::read_to_string(profile.day_path(day)).unwrap(),
        "@event(07:00)[ unclosed\n"
    );
    assert!(load_schedule(&profile, day).days.is_empty());
}

#[test]
fn the_folder_is_a_vault_with_the_vocabulary() {
    let profile = Profile::from_dir(scratch_dir("days-vault"));
    let day = date(2026, 12, 18);
    edit_day(&profile, day, |file| {
        file.put_event(&wake(), Weekdays::NONE)
    })
    .unwrap();
    let vocabulary = profile.days_dir().join(VOCABULARY_FILE);
    let config = profile.days_dir().join(VAULT_CONFIG_FILE);
    assert_eq!(fs::read_to_string(&vocabulary).unwrap(), VOCABULARY);
    assert_eq!(fs::read_to_string(&config).unwrap(), VAULT_CONFIG);

    // The vocabulary is Nitium's and is brought back; the config is the person's.
    fs::write(&vocabulary, "stale").unwrap();
    fs::write(&config, "::kind(config)\n").unwrap();
    edit_day(&profile, day, |file| {
        file.put_event(&meeting(), Weekdays::NONE)
    })
    .unwrap();
    assert_eq!(fs::read_to_string(&vocabulary).unwrap(), VOCABULARY);
    assert_eq!(fs::read_to_string(&config).unwrap(), "::kind(config)\n");
    // Neither is read as a day.
    assert_eq!(
        load_schedule(&profile, Date::constant(2000, 1, 1))
            .days
            .len(),
        1
    );
}

#[test]
fn the_ring_state_round_trips() {
    let profile = Profile::from_dir(scratch_dir("days-state"));
    assert_eq!(
        load_ring_state(&profile, 1_766_000_000),
        RingState::new(1_766_000_000)
    );
    let mut ring_state = RingState::new(1_766_000_000);
    ring_state.snooze(OccurrenceKey::new(date(2026, 12, 18), "a1"), 1_766_000_000);
    save_ring_state(&profile, &ring_state).unwrap();
    let text = fs::read_to_string(profile.ring_state_path()).unwrap();
    assert!(text.contains("\"2026-12-18/a1\""), "{text}");
    assert_eq!(load_ring_state(&profile, 0), ring_state);
}
