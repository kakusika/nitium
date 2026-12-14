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
    latest_frames: Mutex<HashMap<u32, ReceivedFrame>>,
    events: Mutex<VecDeque<HostEvent>>,
    wakeup_scheduled: AtomicBool,
}

impl SharedMailbox {
    fn new() -> Self {
        Self {
            latest_frames: Mutex::new(HashMap::new()),
            events: Mutex::new(VecDeque::new()),
            wakeup_scheduled: AtomicBool::new(false),
        }
    }
}

struct WindowSlot {
    host_ctx: HostWgpuContext,
    blitter: RgbaBlitter,
    next_dmabuf_gen: u64,
    logged_dmabuf_ok: bool,
    fps_meter: FpsMeter,
    current_zoom: f32,
    on_event: Box<dyn Fn(BrowserEvent)>,
}

struct ClientUiState {
    windows: HashMap<u32, WindowSlot>,
    tab_to_window: HashMap<TabId, u32>,
    cmd_sender: CommandSender,
    clipboard: SharedClipboard,
    next_control_id: u64,
    pending_scripts: HashMap<u64, Box<dyn FnOnce(Option<String>)>>,
}

impl ClientUiState {
    fn dispatch_to_tab(&self, tab: TabId, event: BrowserEvent) {
        let win_id = self.tab_to_window.get(&tab).copied().unwrap_or(0);
        if let Some(slot) = self.windows.get(&win_id) {
            (slot.on_event)(event);
        } else if let Some(slot) = self.windows.values().next() {
            (slot.on_event)(event);
        }
    }

    fn dispatch_to_window(&self, window: u32, event: BrowserEvent) {
        if let Some(slot) = self.windows.get(&window) {
            (slot.on_event)(event);
        } else if let Some(slot) = self.windows.values().next() {
            (slot.on_event)(event);
        }
    }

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
                HostEvent::TabOpened { window, tab, url } => {
                    self.tab_to_window.insert(tab, window);
                    self.dispatch_to_window(window, BrowserEvent::TabOpened { tab });
                    self.dispatch_to_window(window, BrowserEvent::Url { tab, url });
                }
                HostEvent::Url { tab, url } => {
                    self.dispatch_to_tab(tab, BrowserEvent::Url { tab, url });
                }
                HostEvent::Title { tab, title } => {
                    self.dispatch_to_tab(tab, BrowserEvent::Title { tab, title });
                }
                HostEvent::Loading { tab, loading } => {
                    self.dispatch_to_tab(tab, BrowserEvent::Loading { tab, loading });
                }
                HostEvent::History {
                    tab,
                    can_go_back,
                    can_go_forward,
                } => {
                    self.dispatch_to_tab(
                        tab,
                        BrowserEvent::History {
                            tab,
                            can_go_back,
                            can_go_forward,
                        },
                    );
                }
                HostEvent::Cursor { tab, cursor } => {
                    self.dispatch_to_tab(
                        tab,
                        BrowserEvent::Cursor {
                            tab,
                            cursor: intern_cursor(&cursor),
                        },
                    );
                }
                HostEvent::InputMethod { tab, field } => {
                    let field = field.map(|[x, y, width, height]| DeviceRect {
                        x,
                        y,
                        width,
                        height,
                    });
                    self.dispatch_to_tab(tab, BrowserEvent::InputMethod { tab, field });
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
                    let window = self.tab_to_window.get(&tab).copied().unwrap_or(0);
                    let menu = build_context_menu(
                        window,
                        tab,
                        control,
                        editable,
                        link_url,
                        media_url,
                        selection_text,
                        can_go_back,
                        can_go_forward,
                        Rc::clone(&self.cmd_sender),
                        self.clipboard.clone(),
                    );
                    self.dispatch_to_tab(tab, BrowserEvent::ContextMenu { tab, menu });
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
                    self.dispatch_to_tab(
                        tab,
                        BrowserEvent::Dialog {
                            owner: DialogOwner::Tab(tab),
                            dialog,
                        },
                    );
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
                    self.dispatch_to_tab(
                        tab,
                        BrowserEvent::Dialog {
                            owner: DialogOwner::Tab(tab),
                            dialog,
                        },
                    );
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
                    self.dispatch_to_tab(
                        tab,
                        BrowserEvent::Favicon {
                            tab,
                            width,
                            height,
                            rgba,
                        },
                    );
                }
                HostEvent::Zoom { window, zoom } => {
                    if let Some(slot) = self.windows.get_mut(&window) {
                        slot.current_zoom = zoom;
                    }
                }
                HostEvent::DownloadStarted {
                    tab,
                    id,
                    url,
                    filename,
                    path,
                    total_bytes,
                } => {
                    self.dispatch_to_tab(
                        tab,
                        BrowserEvent::DownloadStarted {
                            tab,
                            id,
                            url,
                            filename,
                            path,
                            total_bytes,
                        },
                    );
                }
                HostEvent::DownloadProgress {
                    tab,
                    id,
                    received_bytes,
                    total_bytes,
                } => {
                    self.dispatch_to_tab(
                        tab,
                        BrowserEvent::DownloadProgress {
                            tab,
                            id,
                            received_bytes,
                            total_bytes,
                        },
                    );
                }
                HostEvent::DownloadFinished {
                    tab,
                    id,
                    path,
                    error,
                } => {
                    self.dispatch_to_tab(
                        tab,
                        BrowserEvent::DownloadFinished {
                            tab,
                            id,
                            path,
                            error,
                        },
                    );
                }
                HostEvent::DownloadCancelled { tab, id } => {
                    self.dispatch_to_tab(tab, BrowserEvent::DownloadCancelled { tab, id });
                }
                HostEvent::MediaState {
                    tab,
                    playing,
                    has_media,
                    title,
                } => {
                    self.dispatch_to_tab(
                        tab,
                        BrowserEvent::MediaState {
                            tab,
                            playing,
                            has_media,
                            title,
                        },
                    );
                }
            }
        }

        // Present the latest frame received per window (GPU zero-copy DMA-BUF or memfd SHM).
        let frames: Vec<(u32, ReceivedFrame)> = {
            let mut map = mailbox
                .latest_frames
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.drain().collect()
        };
        for (window_id, frame) in frames {
            let Some(slot) = self.windows.get_mut(&window_id) else {
                continue;
            };
            let import_t0 = if slot.fps_meter.is_enabled() {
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
                    slot.fps_meter.record(w, h, import_ms);
                    (slot.on_event)(BrowserEvent::Frame(image));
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
                    slot.next_dmabuf_gen += 1;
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
                        slot.next_dmabuf_gen,
                    )
                    .and_then(|img| {
                        WgpuTextureImporter::import(NativeFrame::DmaBufImage(img), &slot.host_ctx)
                    }) {
                        Ok(imported) => {
                            if !slot.logged_dmabuf_ok {
                                slot.logged_dmabuf_ok = true;
                                eprintln!(
                                    "nitium-webview-cef: GPU zero-copy DMA-BUF active (win {window_id}, {width}x{height}, modifier=0x{modifier:x})"
                                );
                            }
                            let rgba_tex = slot.blitter.composite_to_rgba8(
                                &slot.host_ctx.device,
                                &slot.host_ctx.queue,
                                &imported.view,
                                imported.size,
                                None,
                            );
                            match slint::Image::try_from(rgba_tex) {
                                Ok(image) => {
                                    let import_ms = import_t0
                                        .map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
                                    slot.fps_meter.record(width, height, import_ms);
                                    (slot.on_event)(BrowserEvent::Frame(image));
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

struct SharedCefProcess {
    ui_state: Rc<RefCell<ClientUiState>>,
    cmd_tx: mpsc::Sender<HostCommand>,
    clipboard: SharedClipboard,
    child: RefCell<Option<Child>>,
    next_tab_id: Cell<TabId>,
    next_script_id: Cell<u64>,
}

impl Drop for SharedCefProcess {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(HostCommand::Shutdown);
        if let Some(mut child) = self.child.borrow_mut().take() {
            let _ = child.wait();
        }
    }
}

/// Multi-tab web browser driven by a shared out-of-process `--cef-host` child process.
pub struct CefBrowser {
    window_id: u32,
    shared: Rc<SharedCefProcess>,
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
                download_dir: config.download_dir,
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
        let mut windows = HashMap::new();
        windows.insert(
            0,
            WindowSlot {
                host_ctx,
                blitter,
                next_dmabuf_gen: 0,
                logged_dmabuf_ok: false,
                fps_meter: FpsMeter::from_env(),
                current_zoom: 1.0,
                on_event: Box::new(on_event),
            },
        );
        let ui_state = Rc::new(RefCell::new(ClientUiState {
            windows,
            tab_to_window: HashMap::new(),
            cmd_sender,
            clipboard: clipboard.clone(),
            next_control_id: 1,
            pending_scripts: HashMap::new(),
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
                            window,
                            width,
                            height,
                            drm_format,
                            modifier,
                            stride,
                            offset,
                            byte_len,
                            is_rgba,
                        }, Some(fd))) => {
                            mailbox_rx
                                .latest_frames
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(
                                    window,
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
                                    },
                                );
                            schedule_ui_wakeup(&mailbox_rx, client_id);
                        }
                        Ok((HostEvent::FrameShm {
                            window,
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
                                mailbox_rx
                                    .latest_frames
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(window, ReceivedFrame::Shm(buf));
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

        let shared = Rc::new(SharedCefProcess {
            ui_state,
            cmd_tx,
            clipboard,
            child: RefCell::new(Some(child)),
            next_tab_id: Cell::new(1),
            next_script_id: Cell::new(1),
        });

        Ok(Self {
            window_id: 0,
            shared,
            last_sent_size: Cell::new((physical_width, physical_height)),
            scale_factor: Cell::new(config.scale_factor),
            buttons: Cell::new(MouseButtonState::default()),
        })
    }

    fn send(&self, cmd: HostCommand) {
        let _ = self.shared.cmd_tx.send(cmd);
    }
}

impl WebEngine for CefBrowser {
    fn open_tab(&self, url: &str, activate: bool) -> TabId {
        let tab = self.shared.next_tab_id.get();
        self.shared.next_tab_id.set(tab + 1);
        if let Ok(mut s) = self.shared.ui_state.try_borrow_mut() {
            s.tab_to_window.insert(tab, self.window_id);
        }
        self.send(HostCommand::OpenTab {
            window: self.window_id,
            tab,
            url: url.to_string(),
            activate,
        });
        tab
    }

    fn close_tab(&self, tab: TabId) {
        if let Ok(mut s) = self.shared.ui_state.try_borrow_mut() {
            s.tab_to_window.remove(&tab);
        }
        self.send(HostCommand::CloseTab { tab });
    }

    fn activate_tab(&self, tab: TabId) {
        if let Ok(mut s) = self.shared.ui_state.try_borrow_mut() {
            s.tab_to_window.insert(tab, self.window_id);
        }
        self.send(HostCommand::ActivateTab {
            window: self.window_id,
            tab,
        });
    }

    fn load_url(&self, url: &str) {
        self.send(HostCommand::LoadUrl {
            window: self.window_id,
            url: url.to_string(),
        });
    }

    fn go_back(&self) {
        self.send(HostCommand::GoBack {
            window: self.window_id,
        });
    }

    fn go_forward(&self) {
        self.send(HostCommand::GoForward {
            window: self.window_id,
        });
    }

    fn reload(&self) {
        self.send(HostCommand::Reload {
            window: self.window_id,
        });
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
            window: self.window_id,
            width: w,
            height: h,
            scale_factor,
        });
    }

    fn handle_wheel(&self, event: &PointerScrollEvent, x: f32, y: f32) {
        let buttons = self.buttons.get();
        let cef_event = scroll_to_cef(event, x, y, self.scale_factor.get(), &buttons);
        self.send(HostCommand::Mouse {
            window: self.window_id,
            event: cef_event.into(),
        });
    }

    fn handle_pointer(&self, event: &PointerEvent, x: f32, y: f32) {
        let mut buttons = self.buttons.get();
        let cef_event = pointer_to_cef(event, x, y, &mut buttons);
        self.buttons.set(buttons);
        if let Some(ev) = cef_event {
            self.send(HostCommand::Mouse {
                window: self.window_id,
                event: ev.into(),
            });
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
                        self.send(HostCommand::ClipboardCopy {
                            window: self.window_id,
                        });
                        return;
                    }
                    ('x' | '\x18', false) => {
                        self.send(HostCommand::ClipboardCut {
                            window: self.window_id,
                        });
                        return;
                    }
                    ('v' | '\x16', false) => {
                        if let Some(text) = self.shared.clipboard.read() {
                            self.send(HostCommand::ClipboardPaste {
                                window: self.window_id,
                                text,
                            });
                        }
                        return;
                    }
                    ('a' | '\x01', false) => {
                        self.send(HostCommand::EditAction {
                            window: self.window_id,
                            action: IpcEditAction::SelectAll,
                        });
                        return;
                    }
                    ('z' | '\x1a', false) => {
                        self.send(HostCommand::EditAction {
                            window: self.window_id,
                            action: IpcEditAction::Undo,
                        });
                        return;
                    }
                    ('z' | '\x1a', true) | ('y' | '\x19', false) => {
                        self.send(HostCommand::EditAction {
                            window: self.window_id,
                            action: IpcEditAction::Redo,
                        });
                        return;
                    }
                    _ => {}
                }
            }
        }
        let buttons = self.buttons.get();
        for ev in key_to_cef(event, is_pressed, &buttons) {
            self.send(HostCommand::Key {
                window: self.window_id,
                event: ev.into(),
            });
        }
    }

    fn ime(&self, action: &ImeAction) {
        let ipc_action = match action {
            ImeAction::Start => IpcImeAction::Start,
            ImeAction::Update(t) => IpcImeAction::Update(t.clone()),
            ImeAction::End(t) => IpcImeAction::End(t.clone()),
            ImeAction::Insert(t) => IpcImeAction::Insert(t.clone()),
        };
        self.send(HostCommand::Ime {
            window: self.window_id,
            action: ipc_action,
        });
    }

    fn set_zoom(&self, zoom: f32) {
        if let Ok(mut s) = self.shared.ui_state.try_borrow_mut()
            && let Some(slot) = s.windows.get_mut(&self.window_id)
        {
            slot.current_zoom = zoom;
        }
        self.send(HostCommand::SetZoom {
            window: self.window_id,
            zoom,
        });
    }

    fn zoom(&self) -> f32 {
        self.shared
            .ui_state
            .try_borrow()
            .ok()
            .and_then(|s| s.windows.get(&self.window_id).map(|slot| slot.current_zoom))
            .unwrap_or(1.0)
    }

    fn evaluate_script(&self, script: &str, on_result: Box<dyn FnOnce(Option<String>)>) {
        let id = self.shared.next_script_id.get();
        self.shared.next_script_id.set(id + 1);
        if let Ok(mut s) = self.shared.ui_state.try_borrow_mut() {
            s.pending_scripts.insert(id, on_result);
            self.send(HostCommand::EvaluateScript {
                window: self.window_id,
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

    fn attach_window(
        &self,
        window_id: u32,
        config: EngineConfig,
        on_event: Box<dyn Fn(BrowserEvent)>,
    ) -> Option<Box<dyn WebEngine>> {
        let physical_width = ((config.viewport_width * config.scale_factor).round() as u32).max(1);
        let physical_height = ((config.viewport_height * config.scale_factor).round() as u32).max(1);
        let blitter = RgbaBlitter::new(&config.device);
        let host_ctx = HostWgpuContext::new(config.device, config.queue);
        self.shared.ui_state.borrow_mut().windows.insert(
            window_id,
            WindowSlot {
                host_ctx,
                blitter,
                next_dmabuf_gen: 0,
                logged_dmabuf_ok: false,
                fps_meter: FpsMeter::from_env(),
                current_zoom: 1.0,
                on_event,
            },
        );
        self.send(HostCommand::Resize {
            window: window_id,
            width: physical_width,
            height: physical_height,
            scale_factor: config.scale_factor,
        });
        Some(Box::new(CefBrowser {
            window_id,
            shared: Rc::clone(&self.shared),
            last_sent_size: Cell::new((physical_width, physical_height)),
            scale_factor: Cell::new(config.scale_factor),
            buttons: Cell::new(MouseButtonState::default()),
        }))
    }

    fn close_window(&self) {
        self.send(HostCommand::CloseWindow {
            window: self.window_id,
        });
        if let Ok(mut s) = self.shared.ui_state.try_borrow_mut() {
            s.windows.remove(&self.window_id);
            s.tab_to_window.retain(|_, w| *w != self.window_id);
        }
    }

    fn supports_tab_transfer(&self) -> bool {
        true
    }

    fn adopt_tab(&self, tab: TabId) {
        if let Ok(mut s) = self.shared.ui_state.try_borrow_mut() {
            s.tab_to_window.insert(tab, self.window_id);
        }
        self.send(HostCommand::AdoptTab {
            window: self.window_id,
            tab,
        });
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
