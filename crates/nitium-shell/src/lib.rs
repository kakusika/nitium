//! Slint UI shell and browser application state for Nitium.
//!
//! This crate does **not** depend on Servo: the rendering engine is injected behind the
//! [`WebEngine`] trait so UI and state changes can be type-checked (`cargo check -p nitium-shell`)
//! without building the web engine.

pub mod browser;
pub mod theme;

use slint::language::{KeyEvent, PointerEvent, PointerScrollEvent};

pub use nitium_core::controls::{
    ControlId, DeviceRect, DialogKind, FileRequest, MenuEntry, PageColorPicker, PageDialog,
    PageFilePicker, PageMenu, PageSelect, Rgb, SelectChoice, TabId,
};
pub use nitium_core::ime::ImeAction;

slint::include_modules!();

/// Something that happened inside the browser engine that the UI should reflect.
pub enum BrowserEvent {
    /// A new frame of the *active* tab is ready to be displayed.
    Frame(slint::Image),
    /// A tab was created by page content (e.g. `window.open`, `target=_blank`).
    TabOpened { tab: TabId },
    /// A tab was closed by page content (e.g. `window.close`).
    TabClosed { tab: TabId },
    /// The URL of a tab changed.
    Url { tab: TabId, url: String },
    /// The document title of a tab changed. `None` means the page has no title.
    Title { tab: TabId, title: Option<String> },
    /// A tab started or finished loading.
    Loading { tab: TabId, loading: bool },
    /// Back/forward availability of a tab changed.
    History {
        tab: TabId,
        can_go_back: bool,
        can_go_forward: bool,
    },
    /// A text field in the page gained (`Some`, with its area) or lost (`None`) focus.
    /// The UI should route text input through the system input method while it has focus.
    InputMethod {
        tab: TabId,
        field: Option<DeviceRect>,
    },
    /// A page or the engine asks the user a question and waits for the answer (script
    /// dialog, permission prompt, HTTP authentication, DevTools connection). Answer it, or
    /// drop it to dismiss.
    Dialog {
        owner: DialogOwner,
        dialog: PageDialog,
    },
    /// The user right-clicked page content. Pick an entry, or drop the menu to dismiss.
    ContextMenu { tab: TabId, menu: PageMenu },
    /// A `<select>` was opened. Submit the choice, or drop it to leave the selection alone.
    SelectPopup { tab: TabId, select: PageSelect },
    /// A page's `<input type=file>` was activated. Answer it, or drop it to dismiss.
    FilePicker {
        tab: TabId,
        picker: PageFilePicker,
    },
    /// A page's `<input type=color>` was activated. Answer it, or drop it to leave the color
    /// unchanged.
    ColorPicker {
        tab: TabId,
        picker: PageColorPicker,
    },
    /// Text to show at the pointer (an element's `title`), or `None` to hide it.
    Tooltip { tab: TabId, text: Option<String> },
    /// The engine withdrew a control it asked for earlier; discard it if still shown.
    ControlHidden { tab: TabId, id: ControlId },
    /// The page wants a different mouse cursor. `cursor` is a CSS cursor name that maps
    /// onto Slint's `MouseCursor` (`"default"`, `"pointer"`, `"text"`, `"ew-resize"`, …).
    Cursor { tab: TabId, cursor: &'static str },
    /// A decoded RGBA8 site favicon bitmap downloaded for `tab`.
    Favicon {
        tab: TabId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

/// Who asked a [`BrowserEvent::Dialog`] question, which decides when it is on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogOwner {
    /// A page: shown while its tab is active, dropped (dismissed) when the tab closes.
    Tab(TabId),
    /// The browser itself (e.g. a DevTools client wants to connect): shown over any tab.
    Browser,
}

impl DialogOwner {
    /// Whether the question is shown while `active` is the active tab.
    pub fn is_shown_with(self, active: Option<TabId>) -> bool {
        match self {
            Self::Tab(tab) => Some(tab) == active,
            Self::Browser => true,
        }
    }
}

/// Abstract browser engine driven by [`browser::BrowserApp`].
pub trait WebEngine {
    fn open_tab(&self, url: &str, activate: bool) -> TabId;
    fn close_tab(&self, tab: TabId);
    fn activate_tab(&self, tab: TabId);
    fn load_url(&self, url: &str);
    fn go_back(&self);
    fn go_forward(&self);
    fn reload(&self);
    fn set_theme(&self, dark_mode: bool);
    fn resize(&self, physical_width: f32, physical_height: f32, scale_factor: f32);
    /// A mouse wheel or touchpad scroll over the page at `(x, y)` (physical pixels). The page
    /// sees it as a DOM `wheel` event and scrolls unless it cancels it.
    fn handle_wheel(&self, event: &PointerScrollEvent, x: f32, y: f32);
    fn handle_pointer(&self, event: &PointerEvent, x: f32, y: f32);
    fn handle_key_event(&self, event: &KeyEvent, is_pressed: bool);
    /// Delivers an input-method step to the focused text field of the active tab.
    fn ime(&self, action: &ImeAction);
    fn set_zoom(&self, zoom: f32);
    fn zoom(&self) -> f32;
    fn evaluate_script(&self, script: &str, on_result: Box<dyn FnOnce(Option<String>)>);
    /// Clears cookies, web storage, and network cache.
    fn clear_browsing_data(&self) {}
}

/// What the web engine starts with.
pub struct EngineConfig {
    pub device: slint::wgpu_30::wgpu::Device,
    pub queue: slint::wgpu_30::wgpu::Queue,
    /// Initial viewport size, in logical pixels.
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub scale_factor: f32,
    /// Display refresh rate in Hz (used by engines to pace OSR rendering).
    pub refresh_rate: u32,
    /// Persistent directory for engine state (cookies, web storage, cache).
    pub profile_dir: Option<std::path::PathBuf>,
    pub dark_mode: bool,
    /// Accept Firefox DevTools connections (each one is confirmed through a
    /// [`DialogOwner::Browser`] dialog).
    pub remote_debugging: bool,
}

/// Factory invoked on `RenderingSetup` once the WGPU device and queue are ready.
/// The callback receives every [`BrowserEvent`] the engine raises.
pub type EngineFactory = Box<
    dyn Fn(EngineConfig, Box<dyn Fn(BrowserEvent)>) -> Result<Box<dyn WebEngine>, String>,
>;

pub use browser::{BrowserApp, BrowserHost};

/// Window-level focus and dialog hooks implemented by every Slint shell (`AppWindow`).
pub trait ShellWindow: slint::ComponentHandle + 'static {
    fn invoke_focus_address(&self);
    fn invoke_focus_content(&self);
    fn invoke_show_dialog(&self);
    fn invoke_show_color_picker(&self);
    fn invoke_focus_find(&self);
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
    let host = configure_host(base_host, weak.clone());
    let browser = BrowserApp::install(
        host,
        app.global::<BrowserLogic>(),
        app.global::<WebviewLogic>(),
        app.global::<Tokens>(),
        cli_args,
        engine_factory,
    );

    let logic = app.global::<BrowserLogic>();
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
        logic.on_show_dialog(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_show_dialog();
            }
        });
    }
    {
        let w = weak.clone();
        logic.on_show_color_picker(move || {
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

    browser
}
