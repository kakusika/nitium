//! Slint UI shell and browser application state for Nitium.
//!
//! This crate does **not** depend on Servo: the rendering engine is injected behind the
//! [`WebEngine`] trait so UI and state changes can be type-checked (`cargo check -p nitium-shell`)
//! without building the web engine.

pub mod browser;
pub mod theme;

use nitium_webview::EngineFactory;

slint::include_modules!();

pub use browser::{AlarmControl, BrowserApp, BrowserHost, RingingAlarm};
pub use nitium_schedule::SNOOZE_SECS;

/// Window-level focus and dialog hooks implemented by every Slint shell (`AppWindow`).
pub trait ShellWindow: slint::ComponentHandle + 'static {
    fn invoke_focus_address(&self);
    fn invoke_focus_content(&self);
    fn invoke_show_dialog(&self);
    fn invoke_show_color_picker(&self);
    fn invoke_focus_find(&self);
}

fn wire_window_hooks<W: ShellWindow>(app: &W, browser: &std::rc::Rc<BrowserApp>)
where
    for<'a> BrowserLogic<'a>: slint::Global<'a, W>,
    for<'a> PageControlsLogic<'a>: slint::Global<'a, W>,
{
    let weak = app.as_weak();
    let logic = app.global::<BrowserLogic>();
    let controls = app.global::<PageControlsLogic>();
    {
        let w = weak.clone();
        logic.on_focus_address(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_focus_address();
            }
        });
    }
    {
        let w = weak.clone();
        logic.on_focus_content(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_focus_content();
            }
        });
    }
    {
        let w = weak.clone();
        controls.on_show_dialog(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_show_dialog();
            }
        });
    }
    {
        let w = weak.clone();
        controls.on_show_color_picker(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_show_color_picker();
            }
        });
    }
    {
        let w = weak.clone();
        logic.on_focus_find(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_focus_find();
            }
        });
    }
    {
        let browser = browser.clone();
        let _ = app.window().set_rendering_notifier(move |rendering, api| {
            browser.on_rendering_notifier(&rendering, api);
        });
    }
}

/// Builds a [`BrowserHost`] bound to `app`, lets the caller attach platform-specific hooks via
/// `configure_host`, installs [`BrowserApp`], wires window focus/dialog forwarding callbacks,
/// and registers the WGPU rendering notifier.
pub fn attach_window<W: ShellWindow>(
    app: &W,
    cli_args: Vec<String>,
    engine_factory: EngineFactory,
    configure_host: impl FnOnce(BrowserHost, slint::Weak<W>) -> BrowserHost,
) -> std::rc::Rc<BrowserApp>
where
    for<'a> BrowserLogic<'a>: slint::Global<'a, W>,
    for<'a> PageControlsLogic<'a>: slint::Global<'a, W>,
    for<'a> SettingsLogic<'a>: slint::Global<'a, W>,
    for<'a> LibraryLogic<'a>: slint::Global<'a, W>,
    for<'a> ScheduleLogic<'a>: slint::Global<'a, W>,
    for<'a> PasswordsLogic<'a>: slint::Global<'a, W>,
    for<'a> ImageViewerLogic<'a>: slint::Global<'a, W>,
    for<'a> WebviewLogic<'a>: slint::Global<'a, W>,
    for<'a> Tokens<'a>: slint::Global<'a, W>,
{
    let weak = app.as_weak();
    let base_host = BrowserHost::new(
        {
            let weak = weak.clone();
            move || weak.upgrade().map_or(1.0, |a| a.window().scale_factor())
        },
        {
            let weak = weak.clone();
            move || {
                if let Some(a) = weak.upgrade() {
                    a.window().request_redraw();
                }
            }
        },
    );
    let host = configure_host(base_host, weak);
    let browser = BrowserApp::install(
        host,
        app.global::<BrowserLogic>(),
        app.global::<PageControlsLogic>(),
        app.global::<SettingsLogic>(),
        app.global::<LibraryLogic>(),
        app.global::<ScheduleLogic>(),
        app.global::<PasswordsLogic>(),
        app.global::<ImageViewerLogic>(),
        app.global::<WebviewLogic>(),
        app.global::<Tokens>(),
        cli_args,
        engine_factory,
    );
    wire_window_hooks(app, &browser);
    browser
}

/// Attaches a secondary browser window to `primary`, sharing persistent stores, downloads,
/// settings, and the single CEF engine process.
pub fn attach_additional_window<W: ShellWindow>(
    app: &W,
    primary: &std::rc::Rc<BrowserApp>,
    urls: Vec<String>,
    configure_host: impl FnOnce(BrowserHost, slint::Weak<W>) -> BrowserHost,
) -> std::rc::Rc<BrowserApp>
where
    for<'a> BrowserLogic<'a>: slint::Global<'a, W>,
    for<'a> PageControlsLogic<'a>: slint::Global<'a, W>,
    for<'a> SettingsLogic<'a>: slint::Global<'a, W>,
    for<'a> LibraryLogic<'a>: slint::Global<'a, W>,
    for<'a> ScheduleLogic<'a>: slint::Global<'a, W>,
    for<'a> PasswordsLogic<'a>: slint::Global<'a, W>,
    for<'a> ImageViewerLogic<'a>: slint::Global<'a, W>,
    for<'a> WebviewLogic<'a>: slint::Global<'a, W>,
    for<'a> Tokens<'a>: slint::Global<'a, W>,
{
    let weak = app.as_weak();
    let base_host = BrowserHost::new(
        {
            let weak = weak.clone();
            move || weak.upgrade().map_or(1.0, |a| a.window().scale_factor())
        },
        {
            let weak = weak.clone();
            move || {
                if let Some(a) = weak.upgrade() {
                    a.window().request_redraw();
                }
            }
        },
    );
    let host = configure_host(base_host, weak);
    let browser = BrowserApp::install_additional(
        primary,
        host,
        app.global::<BrowserLogic>(),
        app.global::<PageControlsLogic>(),
        app.global::<SettingsLogic>(),
        app.global::<LibraryLogic>(),
        app.global::<ScheduleLogic>(),
        app.global::<PasswordsLogic>(),
        app.global::<ImageViewerLogic>(),
        app.global::<WebviewLogic>(),
        app.global::<Tokens>(),
        urls,
    );
    wire_window_hooks(app, &browser);
    browser
}

/// Attaches an additional browser window restored from a [`nitium_store::session::SavedWindowView`].
pub fn attach_restored_window<W: ShellWindow>(
    app: &W,
    peer: &std::rc::Rc<BrowserApp>,
    view: nitium_store::session::SavedWindowView,
    configure_host: impl FnOnce(BrowserHost, slint::Weak<W>) -> BrowserHost,
) -> std::rc::Rc<BrowserApp>
where
    for<'a> BrowserLogic<'a>: slint::Global<'a, W>,
    for<'a> PageControlsLogic<'a>: slint::Global<'a, W>,
    for<'a> SettingsLogic<'a>: slint::Global<'a, W>,
    for<'a> LibraryLogic<'a>: slint::Global<'a, W>,
    for<'a> ScheduleLogic<'a>: slint::Global<'a, W>,
    for<'a> PasswordsLogic<'a>: slint::Global<'a, W>,
    for<'a> ImageViewerLogic<'a>: slint::Global<'a, W>,
    for<'a> WebviewLogic<'a>: slint::Global<'a, W>,
    for<'a> Tokens<'a>: slint::Global<'a, W>,
{
    let weak = app.as_weak();
    let base_host = BrowserHost::new(
        {
            let weak = weak.clone();
            move || weak.upgrade().map_or(1.0, |a| a.window().scale_factor())
        },
        {
            let weak = weak.clone();
            move || {
                if let Some(a) = weak.upgrade() {
                    a.window().request_redraw();
                }
            }
        },
    );
    let host = configure_host(base_host, weak);
    let browser = BrowserApp::install_restored_view(
        peer,
        host,
        app.global::<BrowserLogic>(),
        app.global::<PageControlsLogic>(),
        app.global::<SettingsLogic>(),
        app.global::<LibraryLogic>(),
        app.global::<ScheduleLogic>(),
        app.global::<PasswordsLogic>(),
        app.global::<ImageViewerLogic>(),
        app.global::<WebviewLogic>(),
        app.global::<Tokens>(),
        view,
    );
    wire_window_hooks(app, &browser);
    browser
}

/// Attaches an additional browser window that pulls an existing workspace tab into it.
pub fn attach_window_with_tab<W: ShellWindow>(
    app: &W,
    peer: &std::rc::Rc<BrowserApp>,
    workspace_id: String,
    tab_id: nitium_webview::controls::TabId,
    configure_host: impl FnOnce(BrowserHost, slint::Weak<W>) -> BrowserHost,
) -> std::rc::Rc<BrowserApp>
where
    for<'a> BrowserLogic<'a>: slint::Global<'a, W>,
    for<'a> PageControlsLogic<'a>: slint::Global<'a, W>,
    for<'a> SettingsLogic<'a>: slint::Global<'a, W>,
    for<'a> LibraryLogic<'a>: slint::Global<'a, W>,
    for<'a> ScheduleLogic<'a>: slint::Global<'a, W>,
    for<'a> PasswordsLogic<'a>: slint::Global<'a, W>,
    for<'a> ImageViewerLogic<'a>: slint::Global<'a, W>,
    for<'a> WebviewLogic<'a>: slint::Global<'a, W>,
    for<'a> Tokens<'a>: slint::Global<'a, W>,
{
    let weak = app.as_weak();
    let base_host = BrowserHost::new(
        {
            let weak = weak.clone();
            move || weak.upgrade().map_or(1.0, |a| a.window().scale_factor())
        },
        {
            let weak = weak.clone();
            move || {
                if let Some(a) = weak.upgrade() {
                    a.window().request_redraw();
                }
            }
        },
    );
    let host = configure_host(base_host, weak);
    let browser = BrowserApp::install_pull_tab(
        peer,
        host,
        app.global::<BrowserLogic>(),
        app.global::<PageControlsLogic>(),
        app.global::<SettingsLogic>(),
        app.global::<LibraryLogic>(),
        app.global::<ScheduleLogic>(),
        app.global::<PasswordsLogic>(),
        app.global::<ImageViewerLogic>(),
        app.global::<WebviewLogic>(),
        app.global::<Tokens>(),
        workspace_id,
        tab_id,
    );
    wire_window_hooks(app, &browser);
    browser
}
