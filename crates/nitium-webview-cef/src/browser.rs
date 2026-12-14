//! In-process CEF backend implementing [`nitium_webview::WebEngine`] (Windows / macOS).
//!
//! Thin Slint `Timer` wrapper around [`CefEngineCore`], sharing the exact same tab lifecycle,
//! adblock filter, cosmetic CSS, clipboard JS, and control responders as the Linux host.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use nitium_webview::controls::{ControlId, DeviceRect, TabId};
use nitium_webview::ime::ImeAction;
use nitium_webview::{BrowserEvent, DialogOwner, EngineConfig, WebEngine};
use slint::language::{KeyEvent, PointerEvent, PointerScrollEvent};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use welding::NativeFrame;
use welding::native_frame::HostWgpuContext;

use crate::blit::RgbaBlitter;
use crate::clipboard::SharedClipboard;
use crate::controls::{
    CommandSender, build_auth_dialog, build_context_menu, build_permission_dialog,
};
use crate::diagnostics::FpsMeter;
use crate::engine_core::{CefEngineCore, CefEngineInit, EventSink};
use crate::input::{MouseButtonState, key_to_cef, pointer_to_cef, scroll_to_cef};
use crate::ipc::{HostCommand, HostEvent, IpcEditAction, IpcImeAction};

const PUMP_INTERVAL: Duration = Duration::from_millis(8);

struct InProcessSink {
    events: VecDeque<HostEvent>,
    latest_frame: Option<NativeFrame>,
}

impl InProcessSink {
    fn new() -> Self {
        Self {
            events: VecDeque::new(),
            latest_frame: None,
        }
    }
}

impl EventSink for InProcessSink {
    fn emit(&mut self, event: HostEvent) -> bool {
        self.events.push_back(event);
        true
    }

    fn emit_frame(&mut self, _window: u32, frame: NativeFrame) -> bool {
        self.latest_frame = Some(frame);
        true
    }
}

struct InProcessState {
    core: CefEngineCore,
    sink: InProcessSink,
    pending_cmds: VecDeque<HostCommand>,
    host_ctx: HostWgpuContext,
    blitter: RgbaBlitter,
    clipboard: SharedClipboard,
    fps_meter: FpsMeter,
    next_control_id: u64,
    next_script_id: u64,
    current_zoom: f32,
    pending_scripts: HashMap<u64, Box<dyn FnOnce(Option<String>)>>,
    on_event: Box<dyn Fn(BrowserEvent)>,
}

impl InProcessState {
    fn dispatch_command(&mut self, cmd: HostCommand) {
        self.core.handle_command(cmd, &mut self.sink);
    }

    fn pump(&mut self, cmd_sender: &CommandSender) {
        while let Some(cmd) = self.pending_cmds.pop_front() {
            self.core.handle_command(cmd, &mut self.sink);
        }
        let _ = self.core.tick(&mut self.sink);

        while let Some(ev) = self.sink.events.pop_front() {
            match ev {
                HostEvent::Ready
                | HostEvent::InitFailed { .. }
                | HostEvent::FrameShm { .. }
                | HostEvent::FrameDmaBuf { .. } => {}
                HostEvent::TabOpened { tab, url, .. } => {
                    (self.on_event)(BrowserEvent::TabOpened { tab });
                    (self.on_event)(BrowserEvent::Url { tab, url });
                }
                HostEvent::Url { tab, url } => {
                    (self.on_event)(BrowserEvent::Url { tab, url });
                }
                HostEvent::Title { tab, title } => {
                    (self.on_event)(BrowserEvent::Title { tab, title });
                }
                HostEvent::Loading { tab, loading } => {
                    (self.on_event)(BrowserEvent::Loading { tab, loading });
                }
                HostEvent::History {
                    tab,
                    can_go_back,
                    can_go_forward,
                } => {
                    (self.on_event)(BrowserEvent::History {
                        tab,
                        can_go_back,
                        can_go_forward,
                    });
                }
                HostEvent::Cursor { tab, cursor } => {
                    (self.on_event)(BrowserEvent::Cursor {
                        tab,
                        cursor: intern_cursor(&cursor),
                    });
                }
                HostEvent::InputMethod { tab, field } => {
                    let field = field.map(|[x, y, width, height]| DeviceRect {
                        x,
                        y,
                        width,
                        height,
                    });
                    (self.on_event)(BrowserEvent::InputMethod { tab, field });
                }
                HostEvent::ContextMenu {
                    tab,
                    editable,
                    link_url,
                    media_url,
                    selection_text,
                    can_go_back,
                    can_go_forward,
                } => {
                    let control = ControlId(self.next_control_id);
                    self.next_control_id += 1;
                    let menu = build_context_menu(
                        0,
                        tab,
                        control,
                        editable,
                        link_url,
                        media_url,
                        selection_text,
                        can_go_back,
                        can_go_forward,
                        Rc::clone(cmd_sender),
                        self.clipboard.clone(),
                    );
                    (self.on_event)(BrowserEvent::ContextMenu { tab, menu });
                }
                HostEvent::PermissionRequested {
                    tab,
                    id,
                    origin,
                    message,
                } => {
                    let dialog = build_permission_dialog(
                        tab,
                        id,
                        origin,
                        message,
                        Rc::clone(cmd_sender),
                    );
                    (self.on_event)(BrowserEvent::Dialog {
                        owner: DialogOwner::Tab(tab),
                        dialog,
                    });
                }
                HostEvent::AuthChallenged {
                    tab,
                    id,
                    origin,
                    message,
                } => {
                    let dialog = build_auth_dialog(
                        tab,
                        id,
                        origin,
                        message,
                        Rc::clone(cmd_sender),
                    );
                    (self.on_event)(BrowserEvent::Dialog {
                        owner: DialogOwner::Tab(tab),
                        dialog,
                    });
                }
                HostEvent::ScriptResult { id, result } => {
                    if let Some(cb) = self.pending_scripts.remove(&id) {
                        cb(result);
                    }
                }
                HostEvent::ClipboardWrite { text } => {
                    self.clipboard.write(&text);
                }
                HostEvent::Favicon {
                    tab,
                    width,
                    height,
                    rgba,
                } => {
                    (self.on_event)(BrowserEvent::Favicon {
                        tab,
                        width,
                        height,
                        rgba,
                    });
                }
                HostEvent::Zoom { zoom, .. } => {
                    self.current_zoom = zoom;
                }
                HostEvent::DownloadStarted {
                    tab,
                    id,
                    url,
                    filename,
                    path,
                    total_bytes,
                } => {
                    (self.on_event)(BrowserEvent::DownloadStarted {
                        tab,
                        id,
                        url,
                        filename,
                        path,
                        total_bytes,
                    });
                }
                HostEvent::DownloadProgress {
                    tab,
                    id,
                    received_bytes,
                    total_bytes,
                } => {
                    (self.on_event)(BrowserEvent::DownloadProgress {
                        tab,
                        id,
                        received_bytes,
                        total_bytes,
                    });
                }
                HostEvent::DownloadFinished {
                    tab,
                    id,
                    path,
                    error,
                } => {
                    (self.on_event)(BrowserEvent::DownloadFinished {
                        tab,
                        id,
                        path,
                        error,
                    });
                }
                HostEvent::DownloadCancelled { tab, id } => {
                    (self.on_event)(BrowserEvent::DownloadCancelled { tab, id });
                }
                HostEvent::MediaState {
                    tab,
                    playing,
                    has_media,
                    title,
                } => {
                    (self.on_event)(BrowserEvent::MediaState {
                        tab,
                        playing,
                        has_media,
                        title,
                    });
                }
            }
        }

        if let Some(frame) = self.sink.latest_frame.take() {
            let t0 = Instant::now();
            match frame {
                NativeFrame::CpuBitmap(bmp) => {
                    let width = bmp.size.width;
                    let height = bmp.size.height;
                    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
                    for (dst, src) in buf.make_mut_bytes().chunks_exact_mut(4).zip(bmp.data.chunks_exact(4)) {
                        dst[0] = src[2];
                        dst[1] = src[1];
                        dst[2] = src[0];
                        dst[3] = src[3];
                    }
                    let image = slint::Image::from_rgba8(buf);
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    self.fps_meter.record(width, height, ms);
                    (self.on_event)(BrowserEvent::Frame(image));
                }
                other => {
                    let sz = other.size();
                    if let Ok(texture) = self.blitter.import_native_frame(&self.host_ctx, &other) {
                        if let Ok(image) = texture.try_into() {
                            let ms = t0.elapsed().as_secs_f64() * 1000.0;
                            self.fps_meter.record(sz.width, sz.height, ms);
                            (self.on_event)(BrowserEvent::Frame(image));
                        }
                    }
                }
            }
        }
    }
}

pub struct CefBrowser {
    state: Rc<RefCell<InProcessState>>,
    next_tab_id: std::cell::Cell<TabId>,
    mouse: RefCell<MouseButtonState>,
    scale_factor: RefCell<f32>,
    _pump_timer: slint::Timer,
}

impl CefBrowser {
    pub fn new(
        config: EngineConfig,
        on_event: impl Fn(BrowserEvent) + 'static,
    ) -> Result<Box<dyn WebEngine>, String> {
        let core = CefEngineCore::initialize(CefEngineInit {
            width: config.width,
            height: config.height,
            scale_factor: config.scale_factor,
            frame_rate: config.refresh_rate,
            dark_mode: config.dark_mode,
            profile_dir: config.profile_dir,
            adblock_dir: config.adblock_dir,
            download_dir: config.download_dir,
        })?;

        let blitter = RgbaBlitter::new(&config.device);
        let host_ctx = HostWgpuContext::new(config.device, config.queue);
        let state = Rc::new(RefCell::new(InProcessState {
            core,
            sink: InProcessSink::new(),
            pending_cmds: VecDeque::new(),
            host_ctx,
            blitter,
            clipboard: SharedClipboard::new(),
            fps_meter: FpsMeter::from_env(),
            next_control_id: 1,
            next_script_id: 1,
            current_zoom: 1.0,
            pending_scripts: HashMap::new(),
            on_event: Box::new(on_event),
        }));

        let weak_for_cmd = Rc::downgrade(&state);
        let cmd_sender: CommandSender = Rc::new(move |cmd| {
            if let Some(st) = weak_for_cmd.upgrade() {
                if let Ok(mut guard) = st.try_borrow_mut() {
                    guard.pending_cmds.push_back(cmd);
                }
            }
        });

        let pump_timer = slint::Timer::default();
        let weak_for_timer = Rc::downgrade(&state);
        pump_timer.start(slint::TimerMode::Repeated, PUMP_INTERVAL, move || {
            if let Some(st) = weak_for_timer.upgrade() {
                if let Ok(mut guard) = st.try_borrow_mut() {
                    guard.pump(&cmd_sender);
                }
            }
        });

        Ok(Box::new(Self {
            state,
            next_tab_id: std::cell::Cell::new(1),
            mouse: RefCell::new(MouseButtonState::default()),
            scale_factor: RefCell::new(config.scale_factor),
            _pump_timer: pump_timer,
        }))
    }

    fn send(&self, cmd: HostCommand) {
        if let Ok(mut guard) = self.state.try_borrow_mut() {
            guard.dispatch_command(cmd);
        }
    }
}

impl Drop for CefBrowser {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.try_borrow_mut() {
            guard.core.shutdown();
        }
    }
}

impl WebEngine for CefBrowser {
    fn open_tab(&self, url: &str, activate: bool) -> TabId {
        let tab = self.next_tab_id.get();
        self.next_tab_id.set(tab + 1);
        self.send(HostCommand::OpenTab {
            tab,
            url: url.to_string(),
            activate,
        });
        tab
    }

    fn close_tab(&self, tab: TabId) {
        self.send(HostCommand::CloseTab { tab });
    }

    fn activate_tab(&self, tab: TabId) {
        self.send(HostCommand::ActivateTab { tab });
    }

    fn load_url(&self, url: &str) {
        self.send(HostCommand::LoadUrl {
            url: url.to_string(),
        });
    }

    fn go_back(&self) {
        self.send(HostCommand::GoBack);
    }

    fn go_forward(&self) {
        self.send(HostCommand::GoForward);
    }

    fn reload(&self) {
        self.send(HostCommand::Reload);
    }

    fn set_theme(&self, dark_mode: bool) {
        self.send(HostCommand::SetTheme { dark_mode });
    }

    fn resize(&self, width: f32, height: f32, scale_factor: f32) {
        *self.scale_factor.borrow_mut() = scale_factor;
        self.send(HostCommand::Resize {
            width: width.round().max(1.0) as u32,
            height: height.round().max(1.0) as u32,
            scale_factor,
        });
    }

    fn handle_pointer(&self, event: &PointerEvent, x: f32, y: f32) {
        let mut mouse = self.mouse.borrow_mut();
        if let Some(ev) = pointer_to_cef(event, x, y, &mut mouse) {
            self.send(HostCommand::Mouse(ev.into()));
        }
    }

    fn handle_wheel(&self, event: &PointerScrollEvent, x: f32, y: f32) {
        let scale = *self.scale_factor.borrow();
        let mouse = self.mouse.borrow();
        let ev = scroll_to_cef(event, x, y, scale, &mouse);
        self.send(HostCommand::Mouse(ev.into()));
    }

    fn handle_key_event(&self, event: &KeyEvent, is_pressed: bool) {
        let primary = if cfg!(target_os = "macos") {
            event.modifiers.meta && !event.modifiers.control
        } else {
            event.modifiers.control && !event.modifiers.meta
        };
        if is_pressed && primary && !event.modifiers.alt {
            let mut chars = event.text.as_str().chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                match (ch.to_ascii_lowercase(), event.modifiers.shift) {
                    ('c' | '\x03', false) => {
                        self.send(HostCommand::ClipboardCopy);
                        return;
                    }
                    ('x' | '\x18', false) => {
                        self.send(HostCommand::ClipboardCut);
                        return;
                    }
                    ('v' | '\x16', false) => {
                        let text = self.state.borrow().clipboard.read();
                        if let Some(text) = text {
                            self.send(HostCommand::ClipboardPaste { text });
                        }
                        return;
                    }
                    ('a' | '\x01', false) => {
                        self.send(HostCommand::EditAction(IpcEditAction::SelectAll));
                        return;
                    }
                    ('z' | '\x1a', false) => {
                        self.send(HostCommand::EditAction(IpcEditAction::Undo));
                        return;
                    }
                    ('z' | '\x1a', true) | ('y' | '\x19', false) => {
                        self.send(HostCommand::EditAction(IpcEditAction::Redo));
                        return;
                    }
                    _ => {}
                }
            }
        }
        let buttons = *self.mouse.borrow();
        for ev in key_to_cef(event, is_pressed, &buttons) {
            self.send(HostCommand::Key(ev.into()));
        }
    }

    fn ime(&self, action: &ImeAction) {
        let ipc_action = match action {
            ImeAction::Start => IpcImeAction::Start,
            ImeAction::Update(s) => IpcImeAction::Update(s.clone()),
            ImeAction::End(s) => IpcImeAction::End(s.clone()),
            ImeAction::Insert(s) => IpcImeAction::Insert(s.clone()),
        };
        self.send(HostCommand::Ime(ipc_action));
    }

    fn zoom(&self) -> f32 {
        self.state.borrow().current_zoom
    }

    fn set_zoom(&self, zoom: f32) {
        self.send(HostCommand::SetZoom { zoom });
    }

    fn evaluate_script(&self, script: &str, on_done: Box<dyn FnOnce(Option<String>)>) {
        let id = {
            let mut st = self.state.borrow_mut();
            let id = st.next_script_id;
            st.next_script_id += 1;
            st.pending_scripts.insert(id, on_done);
            id
        };
        self.send(HostCommand::EvaluateScript {
            id,
            script: script.to_string(),
        });
    }

    fn clear_browsing_data(&self) {
        self.send(HostCommand::ClearBrowsingData);
    }

    fn cancel_download(&self, tab: TabId, id: u32) {
        self.send(HostCommand::CancelDownload { tab, id });
    }

    fn pause_download(&self, tab: TabId, id: u32) {
        self.send(HostCommand::PauseDownload { tab, id });
    }

    fn resume_download(&self, tab: TabId, id: u32) {
        self.send(HostCommand::ResumeDownload { tab, id });
    }

    fn set_download_dir(&self, dir: Option<std::path::PathBuf>) {
        self.send(HostCommand::SetDownloadDir { dir });
    }

    fn set_tab_muted(&self, tab: TabId, muted: bool) {
        self.send(HostCommand::SetTabMuted { tab, muted });
    }

    fn toggle_tab_media(&self, tab: TabId) {
        self.send(HostCommand::ToggleTabMedia { tab });
    }

    fn probe_media_states(&self) {
        self.send(HostCommand::ProbeMediaStates);
    }
}

fn intern_cursor(name: &str) -> &'static str {
    match name {
        "pointer" => "pointer",
        "text" => "text",
        "wait" => "wait",
        "crosshair" => "crosshair",
        "move" => "move",
        "not-allowed" => "not-allowed",
        "help" => "help",
        "progress" => "progress",
        "ns-resize" => "ns-resize",
        "ew-resize" => "ew-resize",
        "nesw-resize" => "nesw-resize",
        "nwse-resize" => "nwse-resize",
        "grab" => "grab",
        "grabbing" => "grabbing",
        "zoom-in" => "zoom-in",
        "zoom-out" => "zoom-out",
        "none" => "none",
        _ => "default",
    }
}
