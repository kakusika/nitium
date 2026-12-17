//! Sound and OS notifications for ringing alarms.
//!
//! The shell hands over the full set of ringing alarms whenever it changes
//! ([`nitium_shell::BrowserHost::on_alarms_ringing`]); this module reconciles its own state with
//! it: a chime loops while any alarm rings, and each ringing alarm has one desktop notification
//! that is withdrawn when the alarm stops (where the platform supports withdrawing).
//!
//! Both run on their own threads: opening an audio device or talking to the notification
//! daemon must never stall the UI.

use std::cell::RefCell;
use std::collections::HashMap;
use std::num::NonZero;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use nitium_shell::RingingAlarm;
use rodio::source::{SineWave, Source, Zero};
use rodio::{DeviceSinkBuilder, Player};

thread_local! {
    static ALERTS: RefCell<AlarmAlerts> = RefCell::new(AlarmAlerts::default());
}

/// Brings sound and notifications in line with `ringing` (empty: everything stops).
pub(crate) fn update(ringing: &[RingingAlarm]) {
    ALERTS.with(|alerts| alerts.borrow_mut().update(ringing));
}

#[derive(Default)]
struct AlarmAlerts {
    chime: Option<Chime>,
    /// One open notification per ringing alarm id; dropping the sender withdraws it.
    notifications: HashMap<String, mpsc::Sender<()>>,
}

impl AlarmAlerts {
    fn update(&mut self, ringing: &[RingingAlarm]) {
        if ringing.is_empty() {
            self.chime = None;
        } else if self.chime.is_none() {
            self.chime = Some(Chime::start());
        }

        self.notifications
            .retain(|id, _| ringing.iter().any(|alarm| &alarm.id == id));
        for alarm in ringing {
            if !self.notifications.contains_key(&alarm.id) {
                self.notifications
                    .insert(alarm.id.clone(), show_notification(alarm));
            }
        }
    }
}

/// A chime looping on its own thread until dropped.
struct Chime {
    stop: Arc<AtomicBool>,
}

impl Chime {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let spawned = thread::Builder::new()
            .name("nitium-alarm-sound".into())
            .spawn(move || play_until(&flag));
        if let Err(err) = spawned {
            eprintln!("nitium: cannot start the alarm sound thread: {err}");
        }
        Self { stop }
    }
}

impl Drop for Chime {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn play_until(stop: &AtomicBool) {
    let mut sink = match DeviceSinkBuilder::open_default_sink() {
        Ok(sink) => sink,
        Err(err) => {
            eprintln!("nitium: cannot open the audio device for the alarm sound: {err}");
            return;
        }
    };
    sink.log_on_drop(false);
    let player = Player::connect_new(sink.mixer());
    while !stop.load(Ordering::Relaxed) {
        // Keep one chime queued ahead so the loop has no audible gap.
        if player.len() < 2 {
            append_chime(&player);
        }
        thread::sleep(Duration::from_millis(50));
    }
    player.stop();
}

/// One two-note chime (B5 then E6, each fading like a struck bell) and a pause.
fn append_chime(player: &Player) {
    let note = |freq: f32, millis: u64| {
        let length = Duration::from_millis(millis);
        SineWave::new(freq)
            .take_duration(length)
            .fade_in(Duration::from_millis(4))
            .fade_out(length)
            .amplify(0.35)
    };
    let pause = |millis: u64| {
        Zero::new(NonZero::<u16>::MIN, NonZero::new(48_000).expect("non-zero rate"))
            .take_duration(Duration::from_millis(millis))
    };
    player.append(note(987.77, 220));
    player.append(pause(40));
    player.append(note(1318.51, 420));
    player.append(pause(900));
}

/// Shows a notification for `alarm` on its own thread. Dropping the returned sender withdraws
/// it (on Linux; elsewhere it stays until the user dismisses it).
fn show_notification(alarm: &RingingAlarm) -> mpsc::Sender<()> {
    let (withdraw, withdrawn) = mpsc::channel::<()>();
    let summary = format!("Alarm · {}", alarm.time);
    let body = if alarm.note.trim().is_empty() {
        alarm.label.clone()
    } else {
        format!("{}\n{}", alarm.label, alarm.note.trim())
    };
    let spawned = thread::Builder::new()
        .name("nitium-alarm-notification".into())
        .spawn(move || {
            let mut notification = notify_rust::Notification::new();
            notification
                .appname("Nitium")
                .summary(&summary)
                .body(&body)
                .icon("alarm-symbolic");
            #[cfg(all(unix, not(target_os = "macos")))]
            notification
                .urgency(notify_rust::Urgency::Critical)
                .timeout(notify_rust::Timeout::Never)
                .hint(notify_rust::Hint::Category("alarm".into()));
            match notification.show() {
                Ok(_handle) => {
                    // Blocks until the alarm stops (the sender is dropped).
                    let _ = withdrawn.recv();
                    #[cfg(all(unix, not(target_os = "macos")))]
                    _handle.close();
                }
                Err(err) => eprintln!("nitium: cannot show the alarm notification: {err}"),
            }
        });
    if let Err(err) = spawned {
        eprintln!("nitium: cannot start the alarm notification thread: {err}");
    }
    withdraw
}
