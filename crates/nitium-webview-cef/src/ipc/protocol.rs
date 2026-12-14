//! Typed command/event protocol shared by out-of-process (Linux) and in-process CEF backends.

use nitium_webview::controls::TabId;
use serde::{Deserialize, Serialize};
use welding::{EventModifiers, KeyEvent as CefKeyEvent, KeyEventKind, MouseAction, MouseButton, MouseEvent};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum IpcMouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum IpcMouseAction {
    Pressed,
    Released,
    Moved,
    WheelScrolled { delta_x: i32, delta_y: i32 },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum IpcKeyKind {
    RawKeyDown,
    KeyDown,
    KeyUp,
    Char,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub(crate) struct IpcModifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
    pub left_mouse_button: bool,
    pub middle_mouse_button: bool,
    pub right_mouse_button: bool,
}

impl From<EventModifiers> for IpcModifiers {
    fn from(m: EventModifiers) -> Self {
        Self {
            shift: m.shift,
            ctrl: m.ctrl,
            alt: m.alt,
            meta: m.meta,
            left_mouse_button: m.left_mouse_button,
            middle_mouse_button: m.middle_mouse_button,
            right_mouse_button: m.right_mouse_button,
        }
    }
}

impl From<IpcModifiers> for EventModifiers {
    fn from(m: IpcModifiers) -> Self {
        Self {
            shift: m.shift,
            ctrl: m.ctrl,
            alt: m.alt,
            meta: m.meta,
            left_mouse_button: m.left_mouse_button,
            middle_mouse_button: m.middle_mouse_button,
            right_mouse_button: m.right_mouse_button,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct IpcMouseEvent {
    pub x: i32,
    pub y: i32,
    pub button: IpcMouseButton,
    pub action: IpcMouseAction,
    pub modifiers: IpcModifiers,
}

impl From<MouseEvent> for IpcMouseEvent {
    fn from(e: MouseEvent) -> Self {
        Self {
            x: e.x,
            y: e.y,
            button: match e.button {
                MouseButton::Left => IpcMouseButton::Left,
                MouseButton::Middle => IpcMouseButton::Middle,
                MouseButton::Right => IpcMouseButton::Right,
            },
            action: match e.action {
                MouseAction::Pressed => IpcMouseAction::Pressed,
                MouseAction::Released => IpcMouseAction::Released,
                MouseAction::Moved => IpcMouseAction::Moved,
                MouseAction::WheelScrolled { delta_x, delta_y } => {
                    IpcMouseAction::WheelScrolled { delta_x, delta_y }
                }
            },
            modifiers: e.modifiers.into(),
        }
    }
}

impl From<IpcMouseEvent> for MouseEvent {
    fn from(e: IpcMouseEvent) -> Self {
        Self {
            x: e.x,
            y: e.y,
            button: match e.button {
                IpcMouseButton::Left => MouseButton::Left,
                IpcMouseButton::Middle => MouseButton::Middle,
                IpcMouseButton::Right => MouseButton::Right,
            },
            action: match e.action {
                IpcMouseAction::Pressed => MouseAction::Pressed,
                IpcMouseAction::Released => MouseAction::Released,
                IpcMouseAction::Moved => MouseAction::Moved,
                IpcMouseAction::WheelScrolled { delta_x, delta_y } => {
                    MouseAction::WheelScrolled { delta_x, delta_y }
                }
            },
            modifiers: e.modifiers.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct IpcKeyEvent {
    pub kind: IpcKeyKind,
    pub windows_key_code: i32,
    pub native_key_code: i32,
    pub character: Option<char>,
    pub modifiers: IpcModifiers,
}

impl From<CefKeyEvent> for IpcKeyEvent {
    fn from(e: CefKeyEvent) -> Self {
        Self {
            kind: match e.kind {
                KeyEventKind::RawKeyDown => IpcKeyKind::RawKeyDown,
                KeyEventKind::KeyDown => IpcKeyKind::KeyDown,
                KeyEventKind::KeyUp => IpcKeyKind::KeyUp,
                KeyEventKind::Char => IpcKeyKind::Char,
            },
            windows_key_code: e.windows_key_code,
            native_key_code: e.native_key_code,
            character: e.character,
            modifiers: e.modifiers.into(),
        }
    }
}

impl From<IpcKeyEvent> for CefKeyEvent {
    fn from(e: IpcKeyEvent) -> Self {
        Self {
            kind: match e.kind {
                IpcKeyKind::RawKeyDown => KeyEventKind::RawKeyDown,
                IpcKeyKind::KeyDown => KeyEventKind::KeyDown,
                IpcKeyKind::KeyUp => KeyEventKind::KeyUp,
                IpcKeyKind::Char => KeyEventKind::Char,
            },
            windows_key_code: e.windows_key_code,
            native_key_code: e.native_key_code,
            character: e.character,
            modifiers: e.modifiers.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum IpcImeAction {
    Start,
    Update(String),
    End(String),
    Insert(String),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum IpcEditAction {
    SelectAll,
    Undo,
    Redo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum IpcContextAction {
    OpenLinkInNewTab(String),
    CopyLink(String),
    DownloadUrl(String),
    CopySelection,
    CutSelection,
    PasteClipboard,
    SelectAll,
    Back,
    Forward,
    Reload,
}

// -- Commands (UI -> CEF host) ------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum HostCommand {
    Init {
        width: u32,
        height: u32,
        scale_factor: f32,
        frame_rate: u32,
        dark_mode: bool,
        #[serde(default)]
        profile_dir: Option<std::path::PathBuf>,
        #[serde(default)]
        adblock_dir: Option<std::path::PathBuf>,
        #[serde(default)]
        download_dir: Option<std::path::PathBuf>,
    },
    OpenTab {
        #[serde(default)]
        window: u32,
        tab: TabId,
        url: String,
        activate: bool,
    },
    CloseTab {
        tab: TabId,
    },
    ActivateTab {
        #[serde(default)]
        window: u32,
        tab: TabId,
    },
    CloseWindow {
        window: u32,
    },
    LoadUrl {
        #[serde(default)]
        window: u32,
        url: String,
    },
    GoBack {
        #[serde(default)]
        window: u32,
    },
    GoForward {
        #[serde(default)]
        window: u32,
    },
    Reload {
        #[serde(default)]
        window: u32,
    },
    SetTheme {
        dark_mode: bool,
    },
    Resize {
        #[serde(default)]
        window: u32,
        width: u32,
        height: u32,
        scale_factor: f32,
    },
    Mouse {
        #[serde(default)]
        window: u32,
        event: IpcMouseEvent,
    },
    Key {
        #[serde(default)]
        window: u32,
        event: IpcKeyEvent,
    },
    Ime {
        #[serde(default)]
        window: u32,
        action: IpcImeAction,
    },
    ClipboardCopy {
        #[serde(default)]
        window: u32,
    },
    ClipboardCut {
        #[serde(default)]
        window: u32,
    },
    ClipboardPaste {
        #[serde(default)]
        window: u32,
        text: String,
    },
    EditAction {
        #[serde(default)]
        window: u32,
        action: IpcEditAction,
    },
    SetZoom {
        #[serde(default)]
        window: u32,
        zoom: f32,
    },
    EvaluateScript {
        #[serde(default)]
        window: u32,
        id: u64,
        script: String,
    },
    ClearBrowsingData,
    MenuAction {
        tab: TabId,
        action: IpcContextAction,
    },
    PermissionResponse {
        tab: TabId,
        id: u32,
        allow: bool,
    },
    AuthResponse {
        tab: TabId,
        id: u32,
        credentials: Option<(String, String)>,
    },
    CancelDownload {
        tab: TabId,
        id: u32,
    },
    PauseDownload {
        tab: TabId,
        id: u32,
    },
    ResumeDownload {
        tab: TabId,
        id: u32,
    },
    SetDownloadDir {
        dir: Option<std::path::PathBuf>,
    },
    SetTabMuted {
        tab: TabId,
        muted: bool,
    },
    ToggleTabMedia {
        tab: TabId,
    },
    AdoptTab {
        window: u32,
        tab: TabId,
    },
    ProbeMediaStates,
    Shutdown,
}

// -- Events (CEF host -> UI) --------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum HostEvent {
    Ready,
    InitFailed {
        message: String,
    },
    /// A new active-tab frame written into the attached `memfd` (BGRA8 sRGB).
    FrameShm {
        #[serde(default)]
        window: u32,
        width: u32,
        height: u32,
        byte_len: usize,
    },
    /// A zero-copy GPU DMA-BUF frame whose prime fd is attached via `SCM_RIGHTS`.
    FrameDmaBuf {
        #[serde(default)]
        window: u32,
        width: u32,
        height: u32,
        drm_format: u32,
        modifier: u64,
        stride: u32,
        offset: u64,
        byte_len: u64,
        is_rgba: bool,
    },
    TabOpened {
        #[serde(default)]
        window: u32,
        tab: TabId,
        url: String,
    },
    Url {
        tab: TabId,
        url: String,
    },
    Title {
        tab: TabId,
        title: Option<String>,
    },
    Loading {
        tab: TabId,
        loading: bool,
    },
    History {
        tab: TabId,
        can_go_back: bool,
        can_go_forward: bool,
    },
    Cursor {
        tab: TabId,
        cursor: String,
    },
    InputMethod {
        tab: TabId,
        field: Option<[f32; 4]>,
    },
    ContextMenu {
        tab: TabId,
        editable: bool,
        link_url: String,
        #[serde(default)]
        media_url: String,
        selection_text: String,
        can_go_back: bool,
        can_go_forward: bool,
    },
    PermissionRequested {
        tab: TabId,
        id: u32,
        origin: String,
        message: String,
    },
    AuthChallenged {
        tab: TabId,
        id: u32,
        origin: String,
        message: String,
    },
    ScriptResult {
        id: u64,
        result: Option<String>,
    },
    ClipboardWrite {
        text: String,
    },
    Favicon {
        tab: TabId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    Zoom {
        #[serde(default)]
        window: u32,
        zoom: f32,
    },
    DownloadStarted {
        tab: TabId,
        id: u32,
        url: String,
        filename: String,
        path: std::path::PathBuf,
        total_bytes: Option<u64>,
    },
    DownloadProgress {
        tab: TabId,
        id: u32,
        received_bytes: u64,
        total_bytes: Option<u64>,
    },
    DownloadFinished {
        tab: TabId,
        id: u32,
        path: std::path::PathBuf,
        error: Option<String>,
    },
    DownloadCancelled {
        tab: TabId,
        id: u32,
    },
    MediaState {
        tab: TabId,
        playing: bool,
        has_media: bool,
        title: Option<String>,
    },
}

