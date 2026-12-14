//! Multi-tab CEF browser implementing [`nitium_shell::WebEngine`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use nitium_core::controls::{ControlId, DeviceRect};
use nitium_shell::{BrowserEvent, DialogOwner, EngineConfig, ImeAction, TabId, WebEngine};
use slint::language::{KeyEvent, PointerEvent, PointerScrollEvent};
use slint::{Timer, TimerMode};
use welding::{
    CefRuntime, CefRuntimeConfig, CefSurfaceConfig, CefSurfaceEvent, CefSurfaceProducer,
    FrameTransfer, HostWgpuContext, ImportedTexture, NavigationEvent, PlatformCefConfig,
    PlatformCefProducer, PopupSurface, WebRequestId,
};

use crate::adblock::AdBlocker;
use crate::blit::{PopupOverlay, RgbaBlitter};
use crate::controls::{
    ContextMenuInfo, build_auth_dialog, build_context_menu, build_permission_dialog,
};
use crate::input::{MouseButtonState, cursor_to_css, key_to_cef, pointer_to_cef, scroll_to_cef};
use crate::{resolve_cef_path, resolve_sandbox_mode};

/// Pump interval for CEF's external message loop (matches CEF's 60 Hz OSR frame rate).
const PUMP_INTERVAL: Duration = Duration::from_millis(16);

/// Quiet window after the last resize event before returning to full 60 Hz pumping.
const RESIZE_SETTLE: Duration = Duration::from_millis(80);

/// While actively dragging the window border, pump CEF at ~20 Hz so the page visibly
/// reflows during the drag without starving Slint's main-thread Wayland redraws.
const RESIZE_PUMP_INTERVAL: Duration = Duration::from_millis(50);

/// Probes whether the focused DOM element (traversing open Shadow DOM roots) is an editable
/// text field, returning `[x, y, width, height]` in CSS pixels or `null`.
const IME_FOCUS_PROBE_JS: &str = r#"(() => {
  let el = document.activeElement;
  while (el && el.shadowRoot && el.shadowRoot.activeElement) {
    el = el.shadowRoot.activeElement;
  }
  if (!el) return null;
  const tag = el.tagName;
  const nonText = ['button','submit','reset','checkbox','radio','range','color','file','image','hidden'];
  const editable = el.isContentEditable || tag === 'TEXTAREA' || (tag === 'INPUT' && !nonText.includes((el.type || 'text').toLowerCase()));
  if (!editable) return null;
  const r = el.getBoundingClientRect();
  return [r.left, r.top, r.width, r.height];
})()"#;

pub(crate) struct CefTab {
    pub(crate) producer: PlatformCefProducer,
    current_url: String,
    applied_size: PhysicalSize<u32>,
    applied_scale: f32,
    can_go_back: bool,
    can_go_forward: bool,
    received_first_frame: bool,
    last_frame: Option<ImportedTexture>,
    cached_popup: Option<PopupSurface>,
    last_ime_rect: Option<DeviceRect>,
    /// Countdown ticks before sending an IME focus probe so CEF finishes processing the input.
    ime_probe_delay: u8,
    pending_ime_probe: Option<WebRequestId>,
}

pub(crate) struct CefState {
    runtime: CefRuntime,
    host_ctx: HostWgpuContext,
    blitter: RgbaBlitter,
    adblocker: AdBlocker,
    tabs: HashMap<TabId, CefTab>,
    closing_tabs: Vec<PlatformCefProducer>,
    active: Option<TabId>,
    next_tab_id: TabId,
    next_control_id: u64,
    next_cdp_id: u64,
    viewport_size: PhysicalSize<u32>,
    scale_factor: f32,
    last_resize_event: Option<Instant>,
    last_cef_pump: Instant,
    dark_mode: bool,
    download_dir: Option<PathBuf>,
    buttons: MouseButtonState,
    next_request_id: u64,
    pending_scripts: HashMap<WebRequestId, Box<dyn FnOnce(Option<String>)>>,
}

struct PumpOutput {
    events: Vec<BrowserEvent>,
    scripts: Vec<(Box<dyn FnOnce(Option<String>)>, Option<String>)>,
}

impl CefState {
    pub(crate) fn tab_mut(&mut self, tab: TabId) -> Option<&mut CefTab> {
        self.tabs.get_mut(&tab)
    }

    fn next_control_id(&mut self) -> ControlId {
        let id = ControlId(self.next_control_id);
        self.next_control_id += 1;
        id
    }

    fn apply_theme_to_tab(&mut self, tab_id: TabId) {
        let cdp_id = self.next_cdp_id;
        self.next_cdp_id += 1;
        let scheme = if self.dark_mode { "dark" } else { "light" };
        let msg = format!(
            r#"{{"id":{cdp_id},"method":"Emulation.setEmulatedMedia","params":{{"features":[{{"name":"prefers-color-scheme","value":"{scheme}"}}]}}}}"#
        );
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            let _ = tab.producer.send_devtools_message(&msg);
        }
    }

    fn enable_fetch_adblock_on_tab(&mut self, tab_id: TabId) {
        if !self.adblocker.is_enabled() {
            return;
        }
        let cdp_id = self.next_cdp_id;
        self.next_cdp_id += 1;
        let msg = format!(
            r#"{{"id":{cdp_id},"method":"Fetch.enable","params":{{"patterns":[{{"urlPattern":"*"}}]}}}}"#
        );
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            let _ = tab.producer.send_devtools_message(&msg);
        }
    }

    fn create_tab_internal(&mut self, url: &str, visible: bool) -> Result<TabId, String> {
        let tab_id = self.next_tab_id;
        self.next_tab_id += 1;

        let initial_size = self.viewport_size;
        let initial_scale = self.scale_factor;
        let surface = CefSurfaceConfig {
            initial_url: url.to_string(),
            initial_size,
            scale_factor: initial_scale,
            prefer_accelerated: matches!(
                resolve_frame_transfer(),
                FrameTransfer::PreferGpu | FrameTransfer::GpuOnly
            ),
            devtools_protocol: true,
            handle_permission_requests: true,
            handle_auth_challenges: true,
            download_dir: self.download_dir.clone(),
            ..CefSurfaceConfig::default()
        };
        let mut producer = create_producer(&self.runtime, surface)
            .map_err(|err| format!("failed to create tab {tab_id}: {err}"))?;
        let _ = producer.set_visible(visible);

        self.tabs.insert(
            tab_id,
            CefTab {
                producer,
                current_url: url.to_string(),
                applied_size: initial_size,
                applied_scale: initial_scale,
                can_go_back: false,
                can_go_forward: false,
                received_first_frame: false,
                last_frame: None,
                cached_popup: None,
                last_ime_rect: None,
                ime_probe_delay: 0,
                pending_ime_probe: None,
            },
        );
        self.apply_theme_to_tab(tab_id);
        self.enable_fetch_adblock_on_tab(tab_id);
        Ok(tab_id)
    }

    /// Opens a new tab initiated by page content (`window.open`, `target="_blank"`, or context
    /// menu) and returns the [`BrowserEvent`]s to notify `BrowserApp`.
    pub(crate) fn open_background_tab_for_page(&mut self, url: &str) -> Vec<BrowserEvent> {
        match self.create_tab_internal(url, false) {
            Ok(new_id) => vec![
                BrowserEvent::TabOpened { tab: new_id },
                BrowserEvent::Url {
                    tab: new_id,
                    url: url.to_string(),
                },
            ],
            Err(err) => {
                eprintln!("nitium-webview-cef: {err}");
                Vec::new()
            }
        }
    }

    fn pump(
        &mut self,
        self_weak: &Weak<RefCell<CefState>>,
        on_event_weak: &Weak<dyn Fn(BrowserEvent)>,
    ) -> PumpOutput {
        // While the user is actively dragging the window border, throttle CEF pumping to
        // ~20 Hz so the page visibly updates during the drag while leaving most of the
        // main thread free for Slint/Wayland redraws.
        if let Some(at) = self.last_resize_event {
            if at.elapsed() < RESIZE_SETTLE {
                if self.last_cef_pump.elapsed() < RESIZE_PUMP_INTERVAL {
                    return PumpOutput {
                        events: Vec::new(),
                        scripts: Vec::new(),
                    };
                }
            } else {
                self.last_resize_event = None;
            }
        }
        self.last_cef_pump = Instant::now();

        // Apply settled viewport size / scale changes to the active tab.
        if let Some(active_id) = self.active
            && let Some(tab) = self.tabs.get_mut(&active_id)
        {
            let scale_changed = (tab.applied_scale - self.scale_factor).abs() > f32::EPSILON;
            let size_changed = tab.applied_size != self.viewport_size;
            if scale_changed {
                tab.applied_scale = self.scale_factor;
                tab.applied_size = self.viewport_size;
                let _ = tab.producer.set_scale_factor(self.scale_factor);
                let _ = tab.producer.resize(self.viewport_size);
            } else if size_changed {
                tab.applied_size = self.viewport_size;
                let _ = tab.producer.resize(self.viewport_size);
            }
        }

        self.runtime.do_message_loop_work();

        // Drain closing tabs once CEF confirms shutdown.
        self.closing_tabs.retain(|p| !p.is_closed());

        let mut events = Vec::new();
        let mut scripts = Vec::new();
        let mut new_window_urls = Vec::new();
        let mut context_menus = Vec::new();
        let mut handled_fetch = false;
        let tab_ids: Vec<TabId> = self.tabs.keys().copied().collect();

        for tab_id in tab_ids {
            let Some(tab) = self.tabs.get_mut(&tab_id) else {
                continue;
            };

            // Process CDP events (including `Fetch.requestPaused` for Brave adblock).
            while let Some(raw_cdp) = tab.producer.poll_devtools_message() {
                if self.adblocker.is_enabled()
                    && handle_cdp_fetch_pause(
                        &raw_cdp,
                        &tab.current_url,
                        &mut self.adblocker,
                        &mut self.next_cdp_id,
                        &mut tab.producer,
                    )
                {
                    handled_fetch = true;
                }
            }

            while let Some(ev) = tab.producer.poll_web_event() {
                match ev {
                    CefSurfaceEvent::Navigation(nav) => match nav {
                        NavigationEvent::AddressChanged { url } => {
                            tab.current_url = url.clone();
                            events.push(BrowserEvent::Url { tab: tab_id, url });
                        }
                        NavigationEvent::TitleChanged { title } => {
                            let title = (!title.is_empty()).then_some(title);
                            events.push(BrowserEvent::Title { tab: tab_id, title });
                        }
                        NavigationEvent::LoadStart { .. } => {
                            events.push(BrowserEvent::Loading {
                                tab: tab_id,
                                loading: true,
                            });
                        }
                        NavigationEvent::LoadEnd { .. } | NavigationEvent::LoadError { .. } => {
                            events.push(BrowserEvent::Loading {
                                tab: tab_id,
                                loading: false,
                            });
                            if Some(tab_id) == self.active {
                                tab.ime_probe_delay = 3;
                            }
                        }
                        NavigationEvent::NewWindowRequested { url, .. } => {
                            if !url.is_empty() {
                                new_window_urls.push(url);
                            }
                        }
                        NavigationEvent::ContextMenuRequested {
                            targets,
                            link_url,
                            selection_text,
                            ..
                        } => {
                            context_menus.push((
                                tab_id,
                                ContextMenuInfo {
                                    targets,
                                    link_url,
                                    selection_text,
                                    can_go_back: tab.producer.can_go_back(),
                                    can_go_forward: tab.producer.can_go_forward(),
                                },
                            ));
                        }
                        NavigationEvent::PermissionRequested {
                            id,
                            origin,
                            permissions,
                            ..
                        } => {
                            let dialog = build_permission_dialog(
                                tab_id,
                                id,
                                origin,
                                &permissions,
                                Weak::clone(self_weak),
                            );
                            events.push(BrowserEvent::Dialog {
                                owner: DialogOwner::Tab(tab_id),
                                dialog,
                            });
                        }
                        NavigationEvent::AuthChallenged {
                            id,
                            host,
                            port,
                            realm,
                            is_proxy,
                            ..
                        } => {
                            let dialog = build_auth_dialog(
                                tab_id,
                                id,
                                host,
                                port,
                                realm,
                                is_proxy,
                                Weak::clone(self_weak),
                            );
                            events.push(BrowserEvent::Dialog {
                                owner: DialogOwner::Tab(tab_id),
                                dialog,
                            });
                        }
                        NavigationEvent::DownloadStarted {
                            suggested_filename,
                            destination_path,
                            ..
                        } => {
                            eprintln!(
                                "nitium-webview-cef: download started: {suggested_filename} -> {}",
                                destination_path.display()
                            );
                        }
                        NavigationEvent::DownloadFinished {
                            destination_path,
                            error,
                            ..
                        } => {
                            if let Some(err) = error {
                                eprintln!(
                                    "nitium-webview-cef: download failed ({}): {err}",
                                    destination_path.display()
                                );
                            } else {
                                eprintln!(
                                    "nitium-webview-cef: download finished: {}",
                                    destination_path.display()
                                );
                            }
                        }
                        NavigationEvent::DownloadCancelled {
                            destination_path, ..
                        } => {
                            eprintln!(
                                "nitium-webview-cef: download cancelled: {}",
                                destination_path.display()
                            );
                        }
                        _ => {}
                    },
                    CefSurfaceEvent::ScriptCompleted { id, result } => {
                        if tab.pending_ime_probe == Some(id) {
                            tab.pending_ime_probe = None;
                            if Some(tab_id) == self.active {
                                let field = result
                                    .ok()
                                    .and_then(|json| parse_ime_probe_rect(&json, self.scale_factor));
                                if tab.last_ime_rect != field {
                                    tab.last_ime_rect = field;
                                    events.push(BrowserEvent::InputMethod { tab: tab_id, field });
                                }
                            }
                        } else if let Some(cb) = self.pending_scripts.remove(&id) {
                            scripts.push((cb, result.ok()));
                        }
                    }
                    CefSurfaceEvent::ProducerFailed { message } => {
                        eprintln!("nitium-webview-cef: tab {tab_id} producer failed: {message}");
                    }
                    _ => {}
                }
            }

            let can_go_back = tab.producer.can_go_back();
            let can_go_forward = tab.producer.can_go_forward();
            if can_go_back != tab.can_go_back || can_go_forward != tab.can_go_forward {
                tab.can_go_back = can_go_back;
                tab.can_go_forward = can_go_forward;
                events.push(BrowserEvent::History {
                    tab: tab_id,
                    can_go_back,
                    can_go_forward,
                });
            }

            if Some(tab_id) == self.active {
                if let Some(cursor) = tab.producer.poll_cursor_shape() {
                    events.push(BrowserEvent::Cursor {
                        tab: tab_id,
                        cursor: cursor_to_css(&cursor),
                    });
                }

                // Trigger scheduled IME focus probe once CEF has processed the recent click/key.
                if tab.ime_probe_delay > 0 {
                    tab.ime_probe_delay -= 1;
                    if tab.ime_probe_delay == 0 && tab.pending_ime_probe.is_none() {
                        let req_id = WebRequestId::new(self.next_request_id);
                        self.next_request_id += 1;
                        if tab
                            .producer
                            .request_script_result(req_id, IME_FOCUS_PROBE_JS)
                            .is_ok()
                        {
                            tab.pending_ime_probe = Some(req_id);
                        }
                    }
                }

                // IME composition bounds -> BrowserEvent::InputMethod
                if let Some(ime) = tab.producer.poll_ime_composition() {
                    let rect = DeviceRect {
                        x: ime.bounds.x as f32,
                        y: ime.bounds.y as f32,
                        width: ime.bounds.width.max(1) as f32,
                        height: ime.bounds.height.max(1) as f32,
                    };
                    if tab.last_ime_rect != Some(rect) {
                        tab.last_ime_rect = Some(rect);
                        events.push(BrowserEvent::InputMethod {
                            tab: tab_id,
                            field: Some(rect),
                        });
                    }
                }

                // Track main frame and popup widget surface (`<select>`, date pickers, etc.).
                let mut needs_composite = false;

                match tab.producer.acquire_frame(&self.host_ctx) {
                    Ok(Some(imported)) => {
                        if !tab.received_first_frame {
                            tab.received_first_frame = true;
                            eprintln!(
                                "nitium-webview-cef: tab {tab_id} first frame ({}x{}, {:?})",
                                imported.size.width, imported.size.height, imported.format
                            );
                        }
                        tab.last_frame = Some(imported);
                        needs_composite = true;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        eprintln!("nitium-webview-cef: acquire_frame error: {err}");
                    }
                }

                match tab.producer.popup_rect() {
                    Some(rect) => {
                        match tab.producer.acquire_popup(&self.host_ctx) {
                            Ok(Some(popup)) => {
                                tab.cached_popup = Some(popup);
                                needs_composite = true;
                            }
                            Ok(None) => {
                                if let Some(cached) = tab.cached_popup.as_mut()
                                    && cached.rect != rect
                                {
                                    cached.rect = rect;
                                    needs_composite = true;
                                }
                            }
                            Err(err) => {
                                eprintln!("nitium-webview-cef: acquire_popup error: {err}");
                            }
                        }
                    }
                    None => {
                        if tab.cached_popup.take().is_some() {
                            needs_composite = true;
                        }
                    }
                }

                if needs_composite
                    && let Some(frame) = tab.last_frame.as_ref()
                {
                    let popup = tab.cached_popup.as_ref().map(|p| PopupOverlay {
                        view: &p.texture.view,
                        rect: p.rect,
                    });
                    let rgba_tex = self.blitter.composite_to_rgba8(
                        &self.host_ctx.device,
                        &self.host_ctx.queue,
                        &frame.view,
                        frame.size,
                        popup,
                    );
                    match slint::Image::try_from(rgba_tex) {
                        Ok(image) => events.push(BrowserEvent::Frame(image)),
                        Err(err) => {
                            eprintln!("nitium-webview-cef: failed to wrap wgpu texture: {err}");
                        }
                    }
                }
            }
        }

        // Open tabs requested by page content (`target="_blank"` / `window.open`).
        for url in new_window_urls {
            events.extend(self.open_background_tab_for_page(&url));
        }

        // Construct context menus after releasing tab borrows.
        for (tab_id, info) in context_menus {
            let control = self.next_control_id();
            let menu = build_context_menu(
                tab_id,
                control,
                info,
                Weak::clone(self_weak),
                Weak::clone(on_event_weak),
            );
            events.push(BrowserEvent::ContextMenu { tab: tab_id, menu });
        }

        // Flush any Fetch.continueRequest / Fetch.failRequest replies immediately rather than
        // waiting for the next 8ms tick.
        if handled_fetch {
            self.runtime.do_message_loop_work();
        }

        PumpOutput { events, scripts }
    }

    fn active_tab_mut(&mut self) -> Option<&mut CefTab> {
        let active = self.active?;
        self.tabs.get_mut(&active)
    }
}

/// Multi-tab web browser powered by CEF via `welding`.
pub struct CefBrowser {
    state: Rc<RefCell<CefState>>,
    _on_event: Rc<dyn Fn(BrowserEvent)>,
    _pump_timer: Timer,
}

impl CefBrowser {
    pub fn new(
        config: EngineConfig,
        on_event: impl Fn(BrowserEvent) + 'static,
    ) -> Result<Self, String> {
        let cef_path = resolve_cef_path()?;
        let sandbox = resolve_sandbox_mode();

        let mut rt_config = CefRuntimeConfig::new(&cef_path, sandbox);
        let profile_dir = std::env::var("NITIUM_CEF_PROFILE")
            .ok()
            .map(PathBuf::from)
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|cwd| cwd.join(".cache").join("cef-profile"))
            });
        if let Some(dir) = profile_dir {
            let _ = std::fs::create_dir_all(&dir);
            rt_config.cache_path = Some(dir);
        }

        let runtime = CefRuntime::initialize(rt_config)
            .map_err(|err| format!("CEF initialization failed: {err}"))?;

        let blitter = RgbaBlitter::new(&config.device);
        let host_ctx = HostWgpuContext::new(config.device, config.queue);
        let physical_width = (config.viewport_width * config.scale_factor).max(1.0) as u32;
        let physical_height = (config.viewport_height * config.scale_factor).max(1.0) as u32;

        let download_dir = dirs::download_dir().or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|cwd| cwd.join(".cache").join("downloads"))
        });
        if let Some(dir) = download_dir.as_ref() {
            let _ = std::fs::create_dir_all(dir);
        }

        let state = Rc::new(RefCell::new(CefState {
            runtime,
            host_ctx,
            blitter,
            adblocker: AdBlocker::new(),
            tabs: HashMap::new(),
            closing_tabs: Vec::new(),
            active: None,
            next_tab_id: 1,
            next_control_id: 1,
            next_cdp_id: 1,
            viewport_size: PhysicalSize::new(physical_width, physical_height),
            scale_factor: config.scale_factor,
            last_resize_event: None,
            last_cef_pump: Instant::now() - RESIZE_PUMP_INTERVAL,
            dark_mode: config.dark_mode,
            download_dir,
            buttons: MouseButtonState::default(),
            next_request_id: 1,
            pending_scripts: HashMap::new(),
        }));

        let on_event: Rc<dyn Fn(BrowserEvent)> = Rc::new(on_event);
        let pump_timer = Timer::default();
        {
            let weak = Rc::downgrade(&state);
            let on_event_weak = Rc::downgrade(&on_event);
            let on_event_cb = Rc::clone(&on_event);
            pump_timer.start(TimerMode::Repeated, PUMP_INTERVAL, move || {
                let output = {
                    let Some(state) = weak.upgrade() else {
                        return;
                    };
                    let Ok(mut s) = state.try_borrow_mut() else {
                        return;
                    };
                    s.pump(&weak, &on_event_weak)
                };
                // Deliver callbacks after releasing the RefCell borrow so the UI can freely
                // re-enter WebEngine methods from its event handler.
                for (cb, result) in output.scripts {
                    cb(result);
                }
                for event in output.events {
                    (on_event_cb)(event);
                }
            });
        }

        Ok(Self {
            state,
            _on_event: on_event,
            _pump_timer: pump_timer,
        })
    }
}

impl Drop for CefBrowser {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            let tabs: Vec<CefTab> = state.tabs.drain().map(|(_, t)| t).collect();
            for mut tab in tabs {
                let _ = tab.producer.close();
                state.closing_tabs.push(tab.producer);
            }
            for _ in 0..50 {
                state.runtime.do_message_loop_work();
                state.closing_tabs.retain(|p| !p.is_closed());
                if state.closing_tabs.is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            state.closing_tabs.clear();
        }
    }
}

impl WebEngine for CefBrowser {
    fn open_tab(&self, url: &str, activate: bool) -> TabId {
        let mut state = self.state.borrow_mut();
        let should_activate = activate || state.active.is_none();
        let tab_id = match state.create_tab_internal(url, should_activate) {
            Ok(id) => id,
            Err(err) => {
                eprintln!("nitium-webview-cef: {err}");
                let id = state.next_tab_id;
                state.next_tab_id += 1;
                return id;
            }
        };

        if should_activate {
            if let Some(prev) = state.active_tab_mut() {
                let _ = prev.producer.set_visible(false);
            }
            state.active = Some(tab_id);
        }

        tab_id
    }

    fn close_tab(&self, tab: TabId) {
        let mut state = self.state.borrow_mut();
        if let Some(mut removed) = state.tabs.remove(&tab) {
            let _ = removed.producer.close();
            state.closing_tabs.push(removed.producer);
        }
        if state.active == Some(tab) {
            state.active = None;
        }
    }

    fn activate_tab(&self, tab: TabId) {
        let mut state = self.state.borrow_mut();
        if state.active == Some(tab) || !state.tabs.contains_key(&tab) {
            return;
        }
        if let Some(prev) = state.active_tab_mut() {
            let _ = prev.producer.set_visible(false);
        }
        state.active = Some(tab);
        let size = state.viewport_size;
        let scale = state.scale_factor;
        if let Some(next) = state.tabs.get_mut(&tab) {
            if (next.applied_scale - scale).abs() > f32::EPSILON {
                next.applied_scale = scale;
                next.applied_size = size;
                let _ = next.producer.set_scale_factor(scale);
                let _ = next.producer.resize(size);
            } else if next.applied_size != size {
                next.applied_size = size;
                let _ = next.producer.resize(size);
            }
            let _ = next.producer.set_visible(true);
            let _ = next.producer.request_repaint();
            next.last_ime_rect = None;
            next.ime_probe_delay = 2;
        }
    }

    fn load_url(&self, url: &str) {
        let mut state = self.state.borrow_mut();
        if let Some(tab) = state.active_tab_mut() {
            let _ = tab.producer.navigate_to_url(url);
        }
    }

    fn go_back(&self) {
        let mut state = self.state.borrow_mut();
        if let Some(tab) = state.active_tab_mut() {
            let _ = tab.producer.go_back();
        }
    }

    fn go_forward(&self) {
        let mut state = self.state.borrow_mut();
        if let Some(tab) = state.active_tab_mut() {
            let _ = tab.producer.go_forward();
        }
    }

    fn reload(&self) {
        let mut state = self.state.borrow_mut();
        if let Some(tab) = state.active_tab_mut() {
            let _ = tab.producer.reload();
        }
    }

    fn set_theme(&self, dark_mode: bool) {
        let mut state = self.state.borrow_mut();
        if state.dark_mode == dark_mode {
            return;
        }
        state.dark_mode = dark_mode;
        let tab_ids: Vec<TabId> = state.tabs.keys().copied().collect();
        for tab_id in tab_ids {
            state.apply_theme_to_tab(tab_id);
        }
    }

    fn resize(&self, physical_width: f32, physical_height: f32, scale_factor: f32) {
        let mut state = self.state.borrow_mut();
        let next_size = PhysicalSize::new(
            physical_width.max(1.0) as u32,
            physical_height.max(1.0) as u32,
        );
        if state.viewport_size != next_size
            || (state.scale_factor - scale_factor).abs() > f32::EPSILON
        {
            state.viewport_size = next_size;
            state.scale_factor = scale_factor;
            state.last_resize_event = Some(Instant::now());
        }
    }

    fn handle_wheel(&self, event: &PointerScrollEvent, x: f32, y: f32) {
        let mut state = self.state.borrow_mut();
        let scale = state.scale_factor;
        let buttons = state.buttons;
        let cef_event = scroll_to_cef(event, x, y, scale, &buttons);
        if let Some(tab) = state.active_tab_mut() {
            let _ = tab.producer.send_mouse_input(cef_event);
        }
    }

    fn handle_pointer(&self, event: &PointerEvent, x: f32, y: f32) {
        let mut state = self.state.borrow_mut();
        let mut buttons = state.buttons;
        let cef_event = pointer_to_cef(event, x, y, &mut buttons);
        state.buttons = buttons;
        if let (Some(cef_event), Some(tab)) = (cef_event, state.active_tab_mut()) {
            let is_click_release = matches!(cef_event.action, welding::MouseAction::Released);
            let _ = tab.producer.send_mouse_input(cef_event);
            if is_click_release {
                // Probe focus after CEF finishes dispatching the click (~32ms).
                tab.ime_probe_delay = 4;
            }
        }
    }

    fn handle_key_event(&self, event: &KeyEvent, is_pressed: bool) {
        let mut state = self.state.borrow_mut();
        let buttons = state.buttons;
        let cef_events = key_to_cef(event, is_pressed, &buttons);
        let may_move_focus = is_pressed
            && cef_events
                .first()
                .is_some_and(|e| matches!(e.windows_key_code, 0x09 | 0x0D | 0x1B));
        if let Some(tab) = state.active_tab_mut() {
            for ev in cef_events {
                let _ = tab.producer.send_keyboard_input(ev);
            }
            if may_move_focus {
                tab.ime_probe_delay = 4;
            }
        }
    }

    fn ime(&self, action: &ImeAction) {
        let mut state = self.state.borrow_mut();
        let Some(tab) = state.active_tab_mut() else {
            return;
        };
        match action {
            ImeAction::Start => {}
            ImeAction::Update(text) => {
                let len = text.chars().count() as u32;
                let _ = tab.producer.ime_set_composition(text, (len, len));
            }
            ImeAction::End(text) => {
                if text.is_empty() {
                    let _ = tab.producer.ime_cancel_composition();
                } else {
                    let _ = tab.producer.ime_commit_text(text);
                }
            }
            ImeAction::Insert(text) => {
                let _ = tab.producer.ime_commit_text(text);
            }
        }
    }

    fn set_zoom(&self, zoom: f32) {
        let mut state = self.state.borrow_mut();
        let level = f64::from(zoom.max(0.1)).ln() / 1.2_f64.ln();
        if let Some(tab) = state.active_tab_mut() {
            let _ = tab.producer.set_zoom_level(level);
        }
    }

    fn zoom(&self) -> f32 {
        let state = self.state.borrow();
        let Some(active) = state.active else {
            return 1.0;
        };
        let Some(tab) = state.tabs.get(&active) else {
            return 1.0;
        };
        1.2_f64.powf(tab.producer.zoom_level()) as f32
    }

    fn evaluate_script(&self, script: &str, on_result: Box<dyn FnOnce(Option<String>)>) {
        let mut state = self.state.borrow_mut();
        let id = WebRequestId::new(state.next_request_id);
        state.next_request_id += 1;

        let accepted = state
            .active_tab_mut()
            .is_some_and(|tab| tab.producer.request_script_result(id, script).is_ok());

        if accepted {
            state.pending_scripts.insert(id, on_result);
        } else {
            on_result(None);
        }
    }

    fn clear_browsing_data(&self) {
        let mut state = self.state.borrow_mut();
        if let Some(tab) = state.active_tab_mut() {
            let _ = tab.producer.delete_cookies(None, None);
        }
    }
}

fn resolve_frame_transfer() -> FrameTransfer {
    match std::env::var("NITIUM_CEF_TRANSFER").ok().as_deref() {
        Some("gpu") => FrameTransfer::GpuOnly,
        Some("auto") => FrameTransfer::PreferGpu,
        _ => FrameTransfer::CpuOnly,
    }
}

fn create_producer(
    runtime: &CefRuntime,
    surface: CefSurfaceConfig,
) -> Result<PlatformCefProducer, welding::WeldError> {
    let transfer = resolve_frame_transfer();
    #[cfg(target_os = "linux")]
    {
        let options = welding::linux_cef::LinuxFrameOptions {
            transfer,
            render_node: None,
        };
        welding::linux_cef::LinuxCefProducer::new_with_frame_options(
            runtime,
            PlatformCefConfig { surface },
            options,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        PlatformCefProducer::new_with_transfer(runtime, PlatformCefConfig { surface }, transfer)
    }
}

/// Handles a CDP `Fetch.requestPaused` message, answering with `Fetch.failRequest` when
/// blocked by Brave's `adblock` engine or `Fetch.continueRequest` otherwise.
fn handle_cdp_fetch_pause(
    raw_cdp: &str,
    source_url: &str,
    adblocker: &mut AdBlocker,
    next_cdp_id: &mut u64,
    producer: &mut PlatformCefProducer,
) -> bool {
    if !raw_cdp.contains("Fetch.requestPaused") {
        return false;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_cdp) else {
        return false;
    };
    if val.get("method").and_then(|m| m.as_str()) != Some("Fetch.requestPaused") {
        return false;
    }
    let Some(params) = val.get("params") else {
        return false;
    };
    let Some(request_id) = params.get("requestId").and_then(|r| r.as_str()) else {
        return false;
    };
    let url = params
        .get("request")
        .and_then(|r| r.get("url"))
        .and_then(|u| u.as_str())
        .unwrap_or("");
    let method = params
        .get("request")
        .and_then(|r| r.get("method"))
        .and_then(|m| m.as_str())
        .unwrap_or("GET");
    let resource_type = params
        .get("resourceType")
        .and_then(|t| t.as_str())
        .unwrap_or("Other");

    let cdp_id = *next_cdp_id;
    *next_cdp_id += 1;

    let reply = if adblocker.should_block(url, source_url, resource_type, method) {
        serde_json::json!({
            "id": cdp_id,
            "method": "Fetch.failRequest",
            "params": {
                "requestId": request_id,
                "errorReason": "BlockedByClient"
            }
        })
    } else {
        serde_json::json!({
            "id": cdp_id,
            "method": "Fetch.continueRequest",
            "params": {
                "requestId": request_id
            }
        })
    };

    let _ = producer.send_devtools_message(&reply.to_string());
    true
}

/// Parses the `[x,y,w,h]` JSON array returned by [`IME_FOCUS_PROBE_JS`] into physical pixels.
fn parse_ime_probe_rect(json: &str, scale_factor: f32) -> Option<DeviceRect> {
    let trimmed = json.trim();
    if trimmed == "null" {
        return None;
    }
    let inner = trimmed.strip_prefix('[')?.strip_suffix(']')?;
    let mut parts = inner.split(',').map(|s| s.trim().parse::<f32>().ok());
    let x = parts.next()??;
    let y = parts.next()??;
    let w = parts.next()??;
    let h = parts.next()??;
    Some(DeviceRect {
        x: x * scale_factor,
        y: y * scale_factor,
        width: (w * scale_factor).max(1.0),
        height: (h * scale_factor).max(1.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ime_probe_rect_handles_null_and_bounds() {
        assert_eq!(parse_ime_probe_rect("null", 2.0), None);
        assert_eq!(
            parse_ime_probe_rect("[10.5, 20, 100, 24]", 2.0),
            Some(DeviceRect {
                x: 21.0,
                y: 40.0,
                width: 200.0,
                height: 48.0,
            })
        );
    }
}
