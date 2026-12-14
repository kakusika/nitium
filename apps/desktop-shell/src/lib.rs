//! Desktop Slint UI shell for Nitium.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nitium_shell::BrowserApp;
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

thread_local! {
    /// Active browser controller while the desktop event loop runs, used by the OS theme watcher.
    static ACTIVE_BROWSER: RefCell<Option<Weak<BrowserApp>>> = const { RefCell::new(None) };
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

    let app = AppWindow::new()?;
    nitium_shell::browser::trace_startup("AppWindow::new done");
    let browser = nitium_shell::attach_window(&app, cli_args, engine_factory, |host, weak| {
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
    });
    nitium_shell::browser::trace_startup("BrowserApp::install done");

    ACTIVE_BROWSER.with(|slot| *slot.borrow_mut() = Some(Rc::downgrade(&browser)));
    let theme_watch: Rc<RefCell<Option<origiri_theme::os::Watch>>> = Rc::new(RefCell::new(None));
    {
        let weak = app.as_weak();
        let watch_slot = Rc::clone(&theme_watch);
        slint::Timer::single_shot(Duration::ZERO, move || {
            if ACTIVE_BROWSER.with(|slot| slot.borrow().is_none()) {
                return;
            }
            match origiri_theme::os::watch(move |os| {
                let _ = weak.upgrade_in_event_loop(move |_app| {
                    nitium_shell::theme::update_os_theme(&os);
                    let browser =
                        ACTIVE_BROWSER.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
                    if let Some(browser) = browser {
                        browser.refresh_theme();
                    }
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
        let browser = browser.clone();
        app.window().on_close_requested(move || {
            browser.save_all();
            slint::CloseRequestResponse::HideWindow
        });
    }

    let run_result = app.run();
    ACTIVE_BROWSER.with(|slot| *slot.borrow_mut() = None);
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
