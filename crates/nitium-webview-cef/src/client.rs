//! Out-of-process CEF client implementing [`nitium_webview::WebEngine`] (Linux).
//!
//! Spawns `nitium --cef-host <fd>` over an anonymous `UnixStream::pair()` socket.
//! All `WebEngine` calls enqueue commands non-blockingly; a background reader thread
//! receives events and `memfd` frames, converts BGRA -> RGBA off the UI thread, and
//! wakes Slint via a coalesced `invoke_from_event_loop` callback.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use dpi::PhysicalSize;
use nitium_webview::controls::{ControlId, DeviceRect, TabId};
use nitium_webview::ime::ImeAction;
use nitium_webview::{BrowserEvent, DialogOwner, EngineConfig, WebEngine};
use slint::language::{KeyEvent, PointerEvent, PointerScrollEvent};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use welding::native_frame::{DmaBufImage, DmaBufPlane, HostWgpuContext, NativeFrame, WgpuTextureImporter};
use welding::wgpu;

use crate::blit::RgbaBlitter;
use crate::clipboard::SharedClipboard;
use crate::controls::{
    CommandSender, build_auth_dialog, build_context_menu, build_permission_dialog,
};
use crate::diagnostics::FpsMeter;
use crate::input::{MouseButtonState, key_to_cef, pointer_to_cef, scroll_to_cef};
use crate::ipc::{
    HostCommand, HostEvent, IpcEditAction, IpcImeAction, clear_cloexec, read_memfd_bytes,
    recv_msg, send_msg,
};

enum ReceivedFrame {
    Shm(SharedPixelBuffer<Rgba8Pixel>),
    DmaBuf {
        fd: OwnedFd,
        width: u32,
        height: u32,
        drm_format: u32,
        modifier: u64,
        stride: u32,
        offset: u64,
        byte_len: u64,
        is_rgba: bool,
    },
}

struct SharedMailbox {
    latest_frame: Mutex<Option<ReceivedFrame>>,
    events: Mutex<VecDeque<HostEvent>>,
    wakeup_scheduled: AtomicBool,
}

impl SharedMailbox {
    fn new() -> Self {
        Self {
            latest_frame: Mutex::new(None),
            events: Mutex::new(VecDeque::new()),
            wakeup_scheduled: AtomicBool::new(false),
        }
    }
}

struct ClientUiState {
    host_ctx: HostWgpuContext,
    blitter: RgbaBlitter,
    cmd_sender: CommandSender,
    clipboard: SharedClipboard,
    next_control_id: u64,
    next_dmabuf_gen: u64,
    logged_dmabuf_ok: bool,
    fps_meter: FpsMeter,
    current_zoom: f32,
    pending_scripts: HashMap<u64, Box<dyn FnOnce(Option<String>)>>,
    on_event: Box<dyn Fn(BrowserEvent)>,
}

impl ClientUiState {
    fn drain_mailbox(&mut self, mailbox: &SharedMailbox) {
        mailbox.wakeup_scheduled.store(false, Ordering::Release);

        // Process discrete browser events first.
        let events: Vec<HostEvent> = {
            let mut q = mailbox
                .events
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            q.drain(..).collect()
        };

        for ev in events {
            match ev {
                HostEvent::Ready
                | HostEvent::InitFailed { .. }
                | HostEvent::FrameShm { .. }
                | HostEvent::FrameDmaBuf { .. } => {}
                HostEvent::TabOpened { tab, url } => {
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
                    selection_text,
                    can_go_back,
                    can_go_forward,
                } => {
                    let control = ControlId(self.next_control_id);
                    self.next_control_id += 1;
                    let menu = build_context_menu(
                        tab,
                        control,
                        editable,
                        link_url,
                        selection_text,
                        can_go_back,
                        can_go_forward,
                        Rc::clone(&self.cmd_sender),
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
                        Rc::clone(&self.cmd_sender),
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
                        Rc::clone(&self.cmd_sender),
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
                HostEvent::Zoom { zoom } => {
                    self.current_zoom = zoom;
                }
            }
        }

        // Present the latest frame received from the CEF host (GPU zero-copy DMA-BUF or
        // memfd SHM fallback) to Slint.
        let latest = mailbox
            .latest_frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(frame) = latest {
            let import_t0 = if self.fps_meter.is_enabled() {
                Some(Instant::now())
            } else {
                None
            };
            match frame {
                ReceivedFrame::Shm(pixels) => {
                    let (w, h) = (pixels.width(), pixels.height());
                    let image = slint::Image::from_rgba8(pixels);
                    let import_ms = import_t0
                        .map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
                    self.fps_meter.record(w, h, import_ms);
                    (self.on_event)(BrowserEvent::Frame(image));
                }
                ReceivedFrame::DmaBuf {
                    fd,
                    width,
                    height,
                    drm_format,
                    modifier,
                    stride,
                    offset,
                    byte_len,
                    is_rgba,
                } => {
                    self.next_dmabuf_gen += 1;
                    let format = if is_rgba {
                        wgpu::TextureFormat::Rgba8UnormSrgb
                    } else {
                        wgpu::TextureFormat::Bgra8UnormSrgb
                    };
                    let plane = DmaBufPlane::new(0, offset, byte_len, stride);
                    match DmaBufImage::from_owned_buffers(
                        vec![fd],
                        vec![plane],
                        PhysicalSize::new(width, height),
                        format,
                        drm_format,
                        modifier,
                        self.next_dmabuf_gen,
                    )
                    .and_then(|img| {
                        WgpuTextureImporter::import(NativeFrame::DmaBufImage(img), &self.host_ctx)
                    }) {
                        Ok(imported) => {
                            if !self.logged_dmabuf_ok {
                                self.logged_dmabuf_ok = true;
                                eprintln!(
                                    "nitium-webview-cef: GPU zero-copy DMA-BUF active ({width}x{height}, modifier=0x{modifier:x})"
                                );
                            }
                            let rgba_tex = self.blitter.composite_to_rgba8(
                                &self.host_ctx.device,
                                &self.host_ctx.queue,
                                &imported.view,
                                imported.size,
                                None,
                            );
                            match slint::Image::try_from(rgba_tex) {
                                Ok(image) => {
                                    let import_ms = import_t0
                                        .map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
                                    self.fps_meter.record(width, height, import_ms);
                                    (self.on_event)(BrowserEvent::Frame(image));
                                }
                                Err(err) => {
                                    eprintln!(
                                        "nitium-webview-cef: failed to wrap DMA-BUF texture: {err}"
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            eprintln!("nitium-webview-cef: DMA-BUF import error: {err}");
                        }
                    }
                }
            }
        }
    }
}

/// Multi-tab web browser driven by an out-of-process `--cef-host` child process.
pub struct CefBrowser {
    ui_state: Rc<RefCell<ClientUiState>>,
    cmd_tx: mpsc::Sender<HostCommand>,
    clipboard: SharedClipboard,
    child: RefCell<Option<Child>>,
    next_tab_id: Cell<TabId>,
    next_script_id: Cell<u64>,
    last_sent_size: Cell<(u32, u32)>,
    scale_factor: Cell<f32>,
    buttons: Cell<MouseButtonState>,
}

impl CefBrowser {
    pub fn new(
        config: EngineConfig,
        on_event: impl Fn(BrowserEvent) + 'static,
    ) -> Result<Self, String> {
        let exe = std::env::current_exe()
            .map_err(|err| format!("failed to locate current executable: {err}"))?;
        let (parent_sock, child_sock) = UnixStream::pair()
            .map_err(|err| format!("failed to create IPC socket pair: {err}"))?;
        clear_cloexec(child_sock.as_raw_fd())
            .map_err(|err| format!("failed to clear FD_CLOEXEC on child socket: {err}"))?;

        let mut child = Command::new(&exe)
            .arg("--cef-host")
            .arg(child_sock.as_raw_fd().to_string())
            .spawn()
            .map_err(|err| format!("failed to spawn CEF host process: {err}"))?;
        // Parent no longer needs the child end of the socket pair.
        drop(child_sock);

        let physical_width = (config.viewport_width * config.scale_factor).max(1.0) as u32;
        let physical_height = (config.viewport_height * config.scale_factor).max(1.0) as u32;

        send_msg(
            parent_sock.as_raw_fd(),
            &HostCommand::Init {
                width: physical_width,
                height: physical_height,
                scale_factor: config.scale_factor,
                frame_rate: config.refresh_rate,
                dark_mode: config.dark_mode,
                profile_dir: config.profile_dir,
                adblock_dir: config.adblock_dir,
            },
            None,
        )
        .map_err(|err| format!("failed to send Init to CEF host: {err}"))?;

        match recv_msg::<HostEvent>(parent_sock.as_raw_fd()) {
            Ok((HostEvent::Ready, _)) => {}
            Ok((HostEvent::InitFailed { message }, _)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(message);
            }
            Ok((other, _)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("unexpected handshake event from CEF host: {other:?}"));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("CEF host failed during startup: {err}"));
            }
        }

        // Split into dedicated reader and writer sockets so sending never contends with reading.
        let writer_sock = parent_sock
            .try_clone()
            .map_err(|err| format!("failed to clone IPC socket: {err}"))?;
        let reader_sock = parent_sock;

        let (cmd_tx, cmd_rx) = mpsc::channel::<HostCommand>();
        std::thread::Builder::new()
            .name("nitium-cef-ipc-tx".into())
            .spawn(move || {
                let fd = writer_sock.as_raw_fd();
                while let Ok(cmd) = cmd_rx.recv() {
                    let is_shutdown = matches!(cmd, HostCommand::Shutdown);
                    if send_msg(fd, &cmd, None).is_err() || is_shutdown {
                        break;
                    }
                }
            })
            .map_err(|err| format!("failed to spawn IPC writer thread: {err}"))?;

        let blitter = RgbaBlitter::new(&config.device);
        let host_ctx = HostWgpuContext::new(config.device, config.queue);
        let clipboard = SharedClipboard::new();
        let tx_for_sender = cmd_tx.clone();
        let cmd_sender: CommandSender = Rc::new(move |cmd| {
            let _ = tx_for_sender.send(cmd);
        });
        let ui_state = Rc::new(RefCell::new(ClientUiState {
            host_ctx,
            blitter,
            cmd_sender,
            clipboard: clipboard.clone(),
            next_control_id: 1,
            next_dmabuf_gen: 0,
            logged_dmabuf_ok: false,
            fps_meter: FpsMeter::from_env(),
            current_zoom: 1.0,
            pending_scripts: HashMap::new(),
            on_event: Box::new(on_event),
        }));

        let mailbox = Arc::new(SharedMailbox::new());
        // Pass a Slint-thread-safe Weak handle via a tiny channel-free wakeup: we use a
        // thread-local registry keyed by a monotonic id so `invoke_from_event_loop` stays `Send`.
        let client_id = register_ui_client(Rc::downgrade(&ui_state), Arc::clone(&mailbox));

        let mailbox_rx = Arc::clone(&mailbox);
        std::thread::Builder::new()
            .name("nitium-cef-ipc-rx".into())
            .spawn(move || {
                let fd = reader_sock.as_raw_fd();
                loop {
                    match recv_msg::<HostEvent>(fd) {
                        Ok((HostEvent::FrameDmaBuf {
                            width,
                            height,
                            drm_format,
                            modifier,
                            stride,
                            offset,
                            byte_len,
                            is_rgba,
                        }, Some(fd))) => {
                            *mailbox_rx
                                .latest_frame
                                .lock()
                                .unwrap_or_else(|e| e.into_inner()) = Some(ReceivedFrame::DmaBuf {
                                fd,
                                width,
                                height,
                                drm_format,
                                modifier,
                                stride,
                                offset,
                                byte_len,
                                is_rgba,
                            });
                            schedule_ui_wakeup(&mailbox_rx, client_id);
                        }
                        Ok((HostEvent::FrameShm {
                            width,
                            height,
                            byte_len,
                        }, Some(memfd))) => {
                            if let Ok(mut pixels) = read_memfd_bytes(&memfd, byte_len) {
                                // Convert BGRA8 -> RGBA8 off the Slint main thread.
                                for px in pixels.chunks_exact_mut(4) {
                                    px.swap(0, 2);
                                }
                                let buf =
                                    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&pixels, width, height);
                                *mailbox_rx
                                    .latest_frame
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner()) = Some(ReceivedFrame::Shm(buf));
                                schedule_ui_wakeup(&mailbox_rx, client_id);
                            }
                        }
                        Ok((ev, _)) => {
                            mailbox_rx
                                .events
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push_back(ev);
                            schedule_ui_wakeup(&mailbox_rx, client_id);
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|err| format!("failed to spawn IPC reader thread: {err}"))?;

        Ok(Self {
            ui_state,
            cmd_tx,
            clipboard,
            child: RefCell::new(Some(child)),
            next_tab_id: Cell::new(1),
            next_script_id: Cell::new(1),
            last_sent_size: Cell::new((physical_width, physical_height)),
            scale_factor: Cell::new(config.scale_factor),
            buttons: Cell::new(MouseButtonState::default()),
        })
    }

    fn send(&self, cmd: HostCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
}

impl Drop for CefBrowser {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(HostCommand::Shutdown);
        if let Some(mut child) = self.child.borrow_mut().take() {
            let _ = child.wait();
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

    fn resize(&self, physical_width: f32, physical_height: f32, scale_factor: f32) {
        let w = physical_width.max(1.0) as u32;
        let h = physical_height.max(1.0) as u32;
        if self.last_sent_size.get() == (w, h)
            && (self.scale_factor.get() - scale_factor).abs() <= f32::EPSILON
        {
            return;
        }
        self.last_sent_size.set((w, h));
        self.scale_factor.set(scale_factor);
        self.send(HostCommand::Resize {
            width: w,
            height: h,
            scale_factor,
        });
    }

    fn handle_wheel(&self, event: &PointerScrollEvent, x: f32, y: f32) {
        let buttons = self.buttons.get();
        let cef_event = scroll_to_cef(event, x, y, self.scale_factor.get(), &buttons);
        self.send(HostCommand::Mouse(cef_event.into()));
    }

    fn handle_pointer(&self, event: &PointerEvent, x: f32, y: f32) {
        let mut buttons = self.buttons.get();
        let cef_event = pointer_to_cef(event, x, y, &mut buttons);
        self.buttons.set(buttons);
        if let Some(ev) = cef_event {
            self.send(HostCommand::Mouse(ev.into()));
        }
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
                        if let Some(text) = self.clipboard.read() {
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
        let buttons = self.buttons.get();
        for ev in key_to_cef(event, is_pressed, &buttons) {
            self.send(HostCommand::Key(ev.into()));
        }
    }

    fn ime(&self, action: &ImeAction) {
        let ipc_action = match action {
            ImeAction::Start => IpcImeAction::Start,
            ImeAction::Update(t) => IpcImeAction::Update(t.clone()),
            ImeAction::End(t) => IpcImeAction::End(t.clone()),
            ImeAction::Insert(t) => IpcImeAction::Insert(t.clone()),
        };
        self.send(HostCommand::Ime(ipc_action));
    }

    fn set_zoom(&self, zoom: f32) {
        if let Ok(mut s) = self.ui_state.try_borrow_mut() {
            s.current_zoom = zoom;
        }
        self.send(HostCommand::SetZoom { zoom });
    }

    fn zoom(&self) -> f32 {
        self.ui_state
            .try_borrow()
            .map_or(1.0, |s| s.current_zoom)
    }

    fn evaluate_script(&self, script: &str, on_result: Box<dyn FnOnce(Option<String>)>) {
        let id = self.next_script_id.get();
        self.next_script_id.set(id + 1);
        if let Ok(mut s) = self.ui_state.try_borrow_mut() {
            s.pending_scripts.insert(id, on_result);
            self.send(HostCommand::EvaluateScript {
                id,
                script: script.to_string(),
            });
        } else {
            on_result(None);
        }
    }

    fn clear_browsing_data(&self) {
        self.send(HostCommand::ClearBrowsingData);
    }
}

// -- Main-thread Slint wakeup registry ----------------------------------------

thread_local! {
    static UI_CLIENTS: RefCell<HashMap<u64, (std::rc::Weak<RefCell<ClientUiState>>, Arc<SharedMailbox>)>> =
        RefCell::new(HashMap::new());
    static NEXT_CLIENT_ID: Cell<u64> = const { Cell::new(1) };
}

fn register_ui_client(
    state: std::rc::Weak<RefCell<ClientUiState>>,
    mailbox: Arc<SharedMailbox>,
) -> u64 {
    let id = NEXT_CLIENT_ID.with(|c| {
        let id = c.get();
        c.set(id + 1);
        id
    });
    UI_CLIENTS.with(|map| {
        map.borrow_mut().insert(id, (state, mailbox));
    });
    id
}

fn schedule_ui_wakeup(mailbox: &SharedMailbox, client_id: u64) {
    if mailbox
        .wakeup_scheduled
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let _ = slint::invoke_from_event_loop(move || {
        let entry = UI_CLIENTS.with(|map| map.borrow().get(&client_id).cloned());
        let Some((weak_state, mailbox)) = entry else {
            return;
        };
        let Some(state_rc) = weak_state.upgrade() else {
            UI_CLIENTS.with(|map| {
                map.borrow_mut().remove(&client_id);
            });
            return;
        };
        if let Ok(mut state) = state_rc.try_borrow_mut() {
            state.drain_mailbox(&mailbox);
        }
    });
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
