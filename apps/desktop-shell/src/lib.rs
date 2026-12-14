//! Desktop Slint UI shell for Nitium.

mod alarm_alerts;
pub mod instance_ipc;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub use instance_ipc::try_forward_to_running_instance;
use nitium_shell::{BrowserApp, BrowserHost};
use nitium_webview::EngineFactory;
use nitium_webview::controls::FileRequest;
use origiri_windows::backdrop::{self, Backdrop};
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::window::WindowAttributes;

slint::include_modules!();

impl nitium_shell::ShellWindow for AppWindow {
    fn invoke_focus_address(&self) {
        AppWindow::invoke_focus_address(self);
    }
    fn invoke_focus_content(&self) {
        AppWindow::invoke_focus_content(self);
    }
    fn invoke_show_dialog(&self) {
        AppWindow::invoke_show_dialog(self);
    }
    fn invoke_show_color_picker(&self) {
        AppWindow::invoke_show_color_picker(self);
    }
    fn invoke_focus_find(&self) {
        AppWindow::invoke_focus_find(self);
    }
}

/// Set once a window was created transparent for the system backdrop ([`window_attributes`]).
static TRANSPARENT_WINDOWS: AtomicBool = AtomicBool::new(false);

struct LiveWindow {
    id: u64,
    #[allow(dead_code)]
    app: AppWindow,
    browser: Rc<BrowserApp>,
}

thread_local! {
    /// All open browser windows while the desktop event loop runs.
    static LIVE_WINDOWS: RefCell<Vec<LiveWindow>> = const { RefCell::new(Vec::new()) };
    /// Weak reference to the primary window's controller (owns the shared CEF host process).
    static PRIMARY_BROWSER: RefCell<Option<Weak<BrowserApp>>> = const { RefCell::new(None) };
    static NEXT_WINDOW_ENTRY_ID: Cell<u64> = const { Cell::new(1) };
}

fn next_window_entry_id() -> u64 {
    NEXT_WINDOW_ENTRY_ID.with(|c| {
        let id = c.get();
        c.set(id + 1);
        id
    })
}

fn configure_desktop_host(host: BrowserHost, weak: slint::Weak<AppWindow>) -> BrowserHost {
    host.with_refresh_rate({
        let weak = weak.clone();
        move || {
            weak.upgrade()
                .and_then(|a| {
                    a.window()
                        .with_winit_window(|native| {
                            native
                                .current_monitor()
                                .or_else(|| native.primary_monitor())
                                .and_then(|m| m.refresh_rate_millihertz())
                        })
                        .flatten()
                })
                .map(|mhz| ((mhz + 500) / 1000).clamp(30, 240))
                .unwrap_or(60)
        }
    })
    .with_backdrop(backdrop_active)
    .on_theme_applied({
        let weak = weak.clone();
        move |_theme, is_dark| apply_backdrop(&weak, is_dark)
    })
    .on_pick_files({
        let weak = weak.clone();
        move |request, done| pick_files(weak.clone(), request, done)
    })
    .on_copy_text(|text| {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            let _ = cb.set_text(text.to_string());
        }
    })
    .on_copy_image(|width, height, rgba| {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            let _ = cb.set_image(arboard::ImageData {
                width: width as usize,
                height: height as usize,
                bytes: std::borrow::Cow::Borrowed(rgba),
            });
        }
    })
    .on_save_file({
        let weak = weak.clone();
        move |suggested, done| save_file(weak.clone(), suggested, done)
    })
    .on_alarms_ringing(alarm_alerts::update)
    .on_open_new_window(|urls| spawn_additional_window(urls))
    .on_open_new_window_with_tab(|workspace_id, tab_id| spawn_window_with_tab(workspace_id, tab_id))
}

fn spawn_window_with_tab(workspace_id: String, tab_id: nitium_webview::controls::TabId) {
    let peer = LIVE_WINDOWS.with(|list| list.borrow().first().map(|w| w.browser.clone()));
    let Some(peer) = peer else {
        return;
    };
    let app = match AppWindow::new() {
        Ok(app) => app,
        Err(err) => {
            eprintln!("nitium: cannot create new window for tab: {err}");
            return;
        }
    };
    let browser = nitium_shell::attach_window_with_tab(
        &app,
        &peer,
        workspace_id,
        tab_id,
        configure_desktop_host,
    );
    register_additional_window(app, browser, true);
}

fn spawn_additional_window(urls: Vec<String>) {
    let parent = LIVE_WINDOWS.with(|list| list.borrow().first().map(|w| w.browser.clone()));
    let Some(parent) = parent else {
        return;
    };
    let app = match AppWindow::new() {
        Ok(app) => app,
        Err(err) => {
            eprintln!("nitium: cannot create new window: {err}");
            return;
        }
    };
    let browser =
        nitium_shell::attach_additional_window(&app, &parent, urls, configure_desktop_host);
    register_additional_window(app, browser, true);
}

fn spawn_restored_window(view: nitium_store::session::SavedWindowView) {
    let peer = LIVE_WINDOWS.with(|list| list.borrow().first().map(|w| w.browser.clone()));
    let Some(peer) = peer else {
        return;
    };
    let app = match AppWindow::new() {
        Ok(app) => app,
        Err(err) => {
            eprintln!("nitium: cannot restore window: {err}");
            return;
        }
    };
    let browser =
        nitium_shell::attach_restored_window(&app, &peer, view, configure_desktop_host);
    register_additional_window(app, browser, false);
}

fn register_additional_window(app: AppWindow, browser: Rc<BrowserApp>, persist_now: bool) {
    let entry_id = next_window_entry_id();
    {
        let browser_for_close = browser.clone();
        app.window().on_close_requested(move || {
            browser_for_close.close_window_cleanup();
            LIVE_WINDOWS.with(|list| {
                list.borrow_mut().retain(|w| w.id != entry_id);
            });
            slint::CloseRequestResponse::HideWindow
        });
    }
    if let Err(err) = app.show() {
        eprintln!("nitium: cannot show new window: {err}");
        return;
    }
    LIVE_WINDOWS.with(|list| {
        list.borrow_mut().push(LiveWindow {
            id: entry_id,
            app,
            browser: browser.clone(),
        });
    });
    if persist_now {
        browser.save_open_windows();
    }
}

/// Reports whether the main window shows a transparent system backdrop (Mica).
fn backdrop_active() -> bool {
    TRANSPARENT_WINDOWS.load(Ordering::Relaxed) && backdrop::is_supported()
}

/// Configures newly created winit windows for transparency when a system backdrop is supported.
fn window_attributes(attributes: WindowAttributes) -> WindowAttributes {
    if backdrop::is_supported() {
        TRANSPARENT_WINDOWS.store(true, Ordering::Relaxed);
        attributes.with_transparent(true)
    } else {
        attributes
    }
}

/// Applies Windows 11 Mica behind `window`, tinted for `is_dark`, once its native window exists.
fn apply_backdrop(window: &slint::Weak<AppWindow>, is_dark: bool) {
    if !backdrop_active() {
        return;
    }
    let weak = window.clone();
    let spawned = slint::spawn_local(async move {
        let Some(window) = weak.upgrade() else {
            return;
        };
        match window.window().winit_window().await {
            Ok(native) => {
                if let Err(err) = backdrop::apply(&*native, Backdrop::Mica, is_dark) {
                    eprintln!("nitium: system backdrop: {err}");
                }
            }
            Err(err) => eprintln!("nitium: system backdrop: no native window: {err}"),
        }
    });
    if let Err(err) = spawned {
        eprintln!("nitium: system backdrop: {err}");
    }
}

/// Runs the Nitium desktop application with the default automatic WGPU configuration.
pub fn run(
    cli_args: Vec<String>,
    engine_factory: EngineFactory,
) -> Result<(), Box<dyn std::error::Error>> {
    run_with_wgpu(
        cli_args,
        slint::wgpu_30::WGPUConfiguration::Automatic(Default::default()),
        engine_factory,
    )
}

/// Runs the Nitium desktop application with an explicit [`slint::wgpu_30::WGPUConfiguration`].
pub fn run_with_wgpu(
    cli_args: Vec<String>,
    wgpu_config: slint::wgpu_30::WGPUConfiguration,
    engine_factory: EngineFactory,
) -> Result<(), Box<dyn std::error::Error>> {
    nitium_shell::browser::trace_startup("desktop_shell::run start");

    if let Err(err) = slint::BackendSelector::new()
        .require_wgpu_30(wgpu_config)
        .with_winit_window_attributes_hook(window_attributes)
        .select()
    {
        eprintln!("nitium: cannot configure wgpu/winit backend: {err}");
    }
    nitium_shell::browser::trace_startup("BackendSelector::select done");

    let restore_windows_on_ready = cli_args.is_empty();
    let app = AppWindow::new()?;
    nitium_shell::browser::trace_startup("AppWindow::new done");
    let browser = nitium_shell::attach_window(&app, cli_args, engine_factory, move |host, weak| {
        let host = configure_desktop_host(host, weak);
        if restore_windows_on_ready {
            host.on_engine_ready(|| {
                let should_restore = LIVE_WINDOWS.with(|list| {
                    list.borrow()
                        .first()
                        .is_some_and(|w| w.browser.restore_session_enabled())
                });
                if !should_restore {
                    return;
                }
                if let Some(profile) = nitium_store::profile::Profile::default_location() {
                    let saved = nitium_store::session::load_open_windows(&profile);
                    // Index 0 was already restored by the first window; restore remaining views.
                    for view in saved.into_iter().skip(1) {
                        spawn_restored_window(view);
                    }
                }
            })
        } else {
            host
        }
    });
    nitium_shell::browser::trace_startup("BrowserApp::install done");

    let primary_entry_id = next_window_entry_id();
    PRIMARY_BROWSER.with(|slot| *slot.borrow_mut() = Some(Rc::downgrade(&browser)));
    let theme_watch: Rc<RefCell<Option<origiri_theme::os::Watch>>> = Rc::new(RefCell::new(None));
    {
        let watch_slot = Rc::clone(&theme_watch);
        slint::Timer::single_shot(Duration::ZERO, move || {
            if PRIMARY_BROWSER.with(|slot| slot.borrow().is_none()) {
                return;
            }
            match origiri_theme::os::watch(move |os| {
                let _ = slint::invoke_from_event_loop(move || {
                    nitium_shell::theme::update_os_theme(&os);
                    LIVE_WINDOWS.with(|list| {
                        for entry in list.borrow().iter() {
                            entry.browser.refresh_theme();
                        }
                    });
                });
            }) {
                Ok(watch) => {
                    *watch_slot.borrow_mut() = Some(watch);
                }
                Err(err) => {
                    eprintln!("nitium: not following the system theme: {err}");
                }
            }
        });
    }

    {
        let browser_for_close = browser.clone();
        app.window().on_close_requested(move || {
            browser_for_close.close_window_cleanup();
            LIVE_WINDOWS.with(|list| {
                list.borrow_mut().retain(|w| w.id != primary_entry_id);
            });
            slint::CloseRequestResponse::HideWindow
        });
    }

    let _instance_server = instance_ipc::InstanceServer::start(|urls| {
        let _ = slint::invoke_from_event_loop(move || {
            spawn_additional_window(urls);
        });
    });

    app.show()?;
    LIVE_WINDOWS.with(|list| {
        list.borrow_mut().push(LiveWindow {
            id: primary_entry_id,
            app,
            browser: browser.clone(),
        });
    });

    let run_result = slint::run_event_loop();
    LIVE_WINDOWS.with(|list| {
        for entry in list.borrow().iter() {
            entry.browser.save_all();
        }
        list.borrow_mut().clear();
    });
    PRIMARY_BROWSER.with(|slot| *slot.borrow_mut() = None);
    *theme_watch.borrow_mut() = None;
    browser.save_all();
    run_result?;
    Ok(())
}

/// Asks for files (or folders) with the desktop's own dialog, modal to the window, and
/// hands the chosen paths to `done` (none if the user cancelled).
fn pick_files(
    window: slint::Weak<AppWindow>,
    request: FileRequest,
    done: Box<dyn FnOnce(Vec<PathBuf>)>,
) {
    let mut dialog = rfd::AsyncFileDialog::new();
    if let Some(app) = window.upgrade() {
        dialog = dialog.set_parent(&app.window().window_handle());
    }
    if !request.extensions.is_empty() && !request.directories {
        dialog = dialog.add_filter("Accepted files", &request.extensions);
    }
    let chosen = async move {
        let handles = match (request.directories, request.multiple) {
            (true, true) => dialog.pick_folders().await,
            (true, false) => dialog.pick_folder().await.map(|handle| vec![handle]),
            (false, true) => dialog.pick_files().await,
            (false, false) => dialog.pick_file().await.map(|handle| vec![handle]),
        };
        let paths = handles
            .unwrap_or_default()
            .iter()
            .map(|handle| handle.path().to_path_buf())
            .collect();
        done(paths);
    };
    if let Err(err) = slint::spawn_local(chosen) {
        eprintln!("nitium: cannot open the file dialog: {err}");
    }
}

/// Asks the user for a destination path to save a file, modal to the desktop window.
fn save_file(
    window: slint::Weak<AppWindow>,
    suggested_name: &str,
    done: Box<dyn FnOnce(Option<PathBuf>)>,
) {
    let mut dialog = rfd::AsyncFileDialog::new();
    if let Some(app) = window.upgrade() {
        dialog = dialog.set_parent(&app.window().window_handle());
    }
    if !suggested_name.is_empty() {
        dialog = dialog.set_file_name(suggested_name);
    }
    let chosen = async move {
        let path = dialog.save_file().await.map(|h| h.path().to_path_buf());
        done(path);
    };
    if let Err(err) = slint::spawn_local(chosen) {
        eprintln!("nitium: cannot open the save dialog: {err}");
    }
}
