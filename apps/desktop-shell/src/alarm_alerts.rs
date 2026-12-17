//! Sound and OS notifications for ringing alarms.
//!
//! The shell hands over the full set of ringing alarms whenever it changes
//! ([`nitium_shell::BrowserHost::on_alarms_ringing`]); this module reconciles its own state with
//! it: a chime loops while any alarm rings, and each ringing alarm has one desktop notification
//! that is withdrawn when the alarm stops (where the platform supports withdrawing). On Linux
//! the notification carries Stop and Snooze buttons, which act like the in-app ones.
//!
//! Both run on their own threads: opening an audio device or talking to the notification
//! daemon must never stall the UI.

use std::cell::RefCell;
use std::collections::HashMap;
use std::num::NonZero;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use nitium_shell::{AlarmControl, RingingAlarm};
use rodio::source::{SineWave, Source, Zero};
use rodio::{DeviceSinkBuilder, Player};

thread_local! {
    static ALERTS: RefCell<AlarmAlerts> = RefCell::new(AlarmAlerts::default());
}

/// Brings sound and notifications in line with `ringing` (empty: everything stops).
pub(crate) fn update(ringing: &[RingingAlarm], control: &AlarmControl) {
    ALERTS.with(|alerts| {
        let mut alerts = alerts.borrow_mut();
        alerts.control = Some(control.clone());
        alerts.update(ringing);
    });
}

#[derive(Default)]
struct AlarmAlerts {
    chime: Option<Chime>,
    /// One open notification per ringing alarm id; dropping the sender withdraws it.
    notifications: HashMap<String, async_channel::Sender<()>>,
    /// Acts on the alarms when a notification button is pressed.
    control: Option<AlarmControl>,
}

/// A notification button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlarmAction {
    Stop,
    Snooze,
}

impl AlarmAction {
    const ALL: [Self; 2] = [Self::Stop, Self::Snooze];

    /// The action key sent to the notification server.
    fn key(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Snooze => "snooze",
        }
    }

    fn label(self) -> String {
        match self {
            Self::Stop => "Stop".to_string(),
            Self::Snooze => format!("Snooze {} min", nitium_shell::SNOOZE_SECS / 60),
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.key() == key)
    }
}

/// Runs `action` on the alarm `id`; called on the UI thread.
fn act(id: &str, action: AlarmAction) {
    // Clone the control out first: stopping announces the new ringing set, which re-enters
    // `update` and borrows the alerts mutably.
    let control = ALERTS.with(|alerts| alerts.borrow().control.clone());
    let Some(control) = control else {
        return;
    };
    match action {
        AlarmAction::Stop => control.stop(id),
        AlarmAction::Snooze => control.snooze(id),
    }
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
fn show_notification(alarm: &RingingAlarm) -> async_channel::Sender<()> {
    let (withdraw, withdrawn) = async_channel::bounded::<()>(1);
    let id = alarm.id.clone();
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
            present(&mut notification, &id, &withdrawn);
        });
    if let Err(err) = spawned {
        eprintln!("nitium: cannot start the alarm notification thread: {err}");
    }
    withdraw
}

/// Shows `notification` with Stop and Snooze buttons and waits for whichever comes first: a
/// button (run on the UI thread) or the alarm stopping (the notification is withdrawn).
///
/// The buttons are read straight from the bus rather than through notify-rust, which stops
/// listening at the first signal about the notification: servers that close the
/// notification before reporting the pressed button (`NotificationClosed`, then
/// `ActionInvoked`) would lose every press. Dismissing the notification leaves the alarm
/// ringing in the app.
#[cfg(all(unix, not(target_os = "macos")))]
fn present(
    notification: &mut notify_rust::Notification,
    id: &str,
    withdrawn: &async_channel::Receiver<()>,
) {
    notification
        .urgency(notify_rust::Urgency::Critical)
        .timeout(notify_rust::Timeout::Never)
        .hint(notify_rust::Hint::Category("alarm".into()));
    for action in AlarmAction::ALL {
        notification.action(action.key(), &action.label());
    }
    // Subscribe before showing it, so a press right after it appears is not missed.
    let buttons = match zbus::block_on(buttons::subscribe()) {
        Ok(buttons) => Some(buttons),
        Err(err) => {
            eprintln!("nitium: cannot listen for alarm notification buttons: {err}");
            None
        }
    };
    let handle = match notification.show() {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("nitium: cannot show the alarm notification: {err}");
            return;
        }
    };
    let notification_id = handle.id();
    let pressed = zbus::block_on(futures_lite::future::or(
        async {
            match buttons {
                Some(mut buttons) => buttons.next_press(notification_id).await,
                None => std::future::pending().await,
            }
        },
        async {
            // Resolves when the alarm stops: the sender is dropped.
            let _ = withdrawn.recv().await;
            handle.close_async().await;
            None
        },
    ));
    if let Some(action) = pressed {
        let id = id.to_string();
        if let Err(err) = slint::invoke_from_event_loop(move || act(&id, action)) {
            eprintln!("nitium: cannot act on the alarm notification: {err}");
        }
    }
}

/// The `ActionInvoked` signals of the desktop notification server.
#[cfg(all(unix, not(target_os = "macos")))]
mod buttons {
    use futures_lite::StreamExt;

    use super::AlarmAction;

    pub(super) struct Buttons {
        stream: zbus::MessageStream,
    }

    pub(super) async fn subscribe() -> zbus::Result<Buttons> {
        let connection = zbus::Connection::session().await?;
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.Notifications")
            .member("ActionInvoked")
            .build()?;
        let stream = zbus::MessageStream::for_match_rule(rule, &connection, None).await?;
        Ok(Buttons { stream })
    }

    impl Buttons {
        /// The next of our buttons pressed on notification `id`; never resolves if the bus
        /// connection ends first.
        pub(super) async fn next_press(&mut self, id: u32) -> Option<AlarmAction> {
            while let Some(message) = self.stream.next().await {
                let Ok(message) = message else {
                    continue;
                };
                if let Ok((pressed_on, key)) = message.body().deserialize::<(u32, String)>()
                    && pressed_on == id
                    && let Some(action) = AlarmAction::from_key(&key)
                {
                    return Some(action);
                }
            }
            std::future::pending().await
        }
    }
}

/// Shows `notification` and keeps the thread until the alarm stops. These platforms neither
/// withdraw notifications nor report buttons through notify-rust.
#[cfg(not(all(unix, not(target_os = "macos"))))]
fn present(
    notification: &mut notify_rust::Notification,
    _id: &str,
    withdrawn: &async_channel::Receiver<()>,
) {
    match notification.show() {
        Ok(_handle) => {
            let _ = withdrawn.recv_blocking();
        }
        Err(err) => eprintln!("nitium: cannot show the alarm notification: {err}"),
    }
}
