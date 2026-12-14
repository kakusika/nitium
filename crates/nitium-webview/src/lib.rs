//! Engine-agnostic WebView contract, page controls, and IME bridge implemented by browser
//! backends (`nitium-webview-cef`, `nitium-webview-servo`) and driven by `nitium-shell`.

pub mod controls;
pub mod ime;

use slint::language::{KeyEvent, PointerEvent, PointerScrollEvent};

use crate::controls::{
    ControlId, DeviceRect, PageColorPicker, PageDialog, PageFilePicker, PageMenu, PageSelect,
    TabId,
};
use crate::ime::ImeAction;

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
    /// A file download started inside `tab`.
    DownloadStarted {
        tab: TabId,
        id: u32,
        url: String,
        filename: String,
        path: std::path::PathBuf,
        total_bytes: Option<u64>,
    },
    /// Throttled progress update for an in-flight download.
    DownloadProgress {
        tab: TabId,
        id: u32,
        received_bytes: u64,
        total_bytes: Option<u64>,
    },
    /// A download finished (`error` is `None` on success).
    DownloadFinished {
        tab: TabId,
        id: u32,
        path: std::path::PathBuf,
        error: Option<String>,
    },
    /// A download was cancelled.
    DownloadCancelled { tab: TabId, id: u32 },
    /// Media playback state reported for `tab` (e.g. playing or paused `<video>`/`<audio>` and optional MediaSession title).
    MediaState {
        tab: TabId,
        playing: bool,
        has_media: bool,
        title: Option<String>,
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

/// Abstract browser engine driven by `nitium-shell`.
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
    /// Requests cancelling an in-flight download initiated by `tab`.
    fn cancel_download(&self, _tab: TabId, _id: u32) {}
    /// Requests pausing an in-flight download initiated by `tab`.
    fn pause_download(&self, _tab: TabId, _id: u32) {}
    /// Requests resuming a paused download initiated by `tab`.
    fn resume_download(&self, _tab: TabId, _id: u32) {}
    /// Updates the default destination directory for future downloads (`None` = OS default).
    fn set_download_dir(&self, _dir: Option<std::path::PathBuf>) {}
    /// Attaches an additional browser window to the same underlying engine runtime (when supported).
    fn attach_window(
        &self,
        _window_id: u32,
        _config: EngineConfig,
        _on_event: Box<dyn Fn(BrowserEvent)>,
    ) -> Option<Box<dyn WebEngine>> {
        None
    }
    /// Detaches this window handle from the shared engine without shutting down other windows.
    fn close_window(&self) {}
    /// Whether this engine supports transferring an existing live `TabId` to another attached
    /// window via `activate_tab(tab)` without closing and reloading the page.
    fn supports_tab_transfer(&self) -> bool {
        false
    }
    /// Transfers ownership of a live background `tab` to this window's engine without
    /// activating or reloading it (used when a peer window closes while keeping playing
    /// media tabs alive).
    fn adopt_tab(&self, _tab: TabId) {}
    /// Mutes or unmutes audio output for `tab`.
    fn set_tab_muted(&self, _tab: TabId, _muted: bool) {}
    /// Toggles play/pause on active `<video>`/`<audio>` elements in `tab`.
    fn toggle_tab_media(&self, _tab: TabId) {}
    /// Probes media playback state across all live tabs and emits [`BrowserEvent::MediaState`].
    fn probe_media_states(&self) {}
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
    /// Persistent cache directory for adblock filter lists and compiled engine.
    pub adblock_dir: Option<std::path::PathBuf>,
    /// Destination directory for downloads (`None` falls back to the OS Downloads folder).
    pub download_dir: Option<std::path::PathBuf>,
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
