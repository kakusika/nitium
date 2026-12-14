//! Multi-tab CEF browser implementing [`nitium_shell::WebEngine`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use dpi::PhysicalSize;
use nitium_shell::{BrowserEvent, EngineConfig, ImeAction, TabId, WebEngine};
use slint::language::{KeyEvent, PointerEvent, PointerScrollEvent};
use slint::{Timer, TimerMode};
use welding::{
    CefRuntime, CefRuntimeConfig, CefSurfaceConfig, CefSurfaceEvent, CefSurfaceProducer,
    FrameTransfer, HostWgpuContext, NavigationEvent, PlatformCefConfig, PlatformCefProducer,
    WebRequestId,
};

use crate::blit::RgbaBlitter;
use crate::input::{MouseButtonState, cursor_to_css, key_to_cef, pointer_to_cef, scroll_to_cef};
use crate::{resolve_cef_path, resolve_sandbox_mode};

/// Pump interval for CEF's external message loop (~120 Hz for smooth video playback).
const PUMP_INTERVAL: Duration = Duration::from_millis(8);

struct CefTab {
    producer: PlatformCefProducer,
    can_go_back: bool,
    can_go_forward: bool,
    received_first_frame: bool,
}

struct CefState {
    runtime: CefRuntime,
    host_ctx: HostWgpuContext,
    blitter: RgbaBlitter,
    tabs: HashMap<TabId, CefTab>,
    closing_tabs: Vec<PlatformCefProducer>,
    active: Option<TabId>,
    next_tab_id: TabId,
    viewport_size: PhysicalSize<u32>,
    scale_factor: f32,
    buttons: MouseButtonState,
    next_request_id: u64,
    pending_scripts: HashMap<WebRequestId, Box<dyn FnOnce(Option<String>)>>,
}

struct PumpOutput {
    events: Vec<BrowserEvent>,
    scripts: Vec<(Box<dyn FnOnce(Option<String>)>, Option<String>)>,
}

impl CefState {
    fn pump(&mut self) -> PumpOutput {
        self.runtime.do_message_loop_work();

        // Drain closing tabs once CEF confirms shutdown.
        self.closing_tabs.retain(|p| !p.is_closed());

        let mut events = Vec::new();
        let mut scripts = Vec::new();
        let tab_ids: Vec<TabId> = self.tabs.keys().copied().collect();

        for tab_id in tab_ids {
            let Some(tab) = self.tabs.get_mut(&tab_id) else {
                continue;
            };

            while let Some(ev) = tab.producer.poll_web_event() {
                match ev {
                    CefSurfaceEvent::Navigation(nav) => match nav {
                        NavigationEvent::AddressChanged { url } => {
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
                        }
                        NavigationEvent::NewWindowRequested { url, .. } => {
                            log::info!("nitium-webview-cef: new window requested: {url}");
                        }
                        _ => {}
                    },
                    CefSurfaceEvent::ScriptCompleted { id, result } => {
                        if let Some(cb) = self.pending_scripts.remove(&id) {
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

                match tab.producer.acquire_frame(&self.host_ctx) {
                    Ok(Some(imported)) => {
                        let rgba_tex = self.blitter.to_rgba8(
                            &self.host_ctx.device,
                            &self.host_ctx.queue,
                            imported.texture,
                            &imported.view,
                            imported.size,
                            imported.format,
                        );
                        match slint::Image::try_from(rgba_tex) {
                            Ok(image) => {
                                if !tab.received_first_frame {
                                    tab.received_first_frame = true;
                                    eprintln!(
                                        "nitium-webview-cef: tab {tab_id} first frame ({}x{}, {:?})",
                                        imported.size.width, imported.size.height, imported.format
                                    );
                                }
                                events.push(BrowserEvent::Frame(image));
                            }
                            Err(err) => {
                                eprintln!("nitium-webview-cef: failed to wrap wgpu texture: {err}");
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        eprintln!("nitium-webview-cef: acquire_frame error: {err}");
                    }
                }
            }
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
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|cwd| cwd.join(".cache").join("cef-profile"))
            });
        if let Some(dir) = profile_dir {
            let _ = std::fs::create_dir_all(&dir);
            rt_config.cache_path = Some(dir);
        }
        // Allow autoplay with sound once user interacts (standard browser behavior) and
        // keep GPU acceleration active.
        let runtime = CefRuntime::initialize(rt_config)
            .map_err(|err| format!("CEF initialization failed: {err}"))?;

        let blitter = RgbaBlitter::new(&config.device);
        let host_ctx = HostWgpuContext::new(config.device, config.queue);
        let physical_width = (config.viewport_width * config.scale_factor).max(1.0) as u32;
        let physical_height = (config.viewport_height * config.scale_factor).max(1.0) as u32;

        let state = Rc::new(RefCell::new(CefState {
            runtime,
            host_ctx,
            blitter,
            tabs: HashMap::new(),
            closing_tabs: Vec::new(),
            active: None,
            next_tab_id: 1,
            viewport_size: PhysicalSize::new(physical_width, physical_height),
            scale_factor: config.scale_factor,
            buttons: MouseButtonState::default(),
            next_request_id: 1,
            pending_scripts: HashMap::new(),
        }));

        let on_event: Rc<dyn Fn(BrowserEvent)> = Rc::new(on_event);
        let pump_timer = Timer::default();
        {
            let weak = Rc::downgrade(&state);
            let on_event = Rc::clone(&on_event);
            pump_timer.start(TimerMode::Repeated, PUMP_INTERVAL, move || {
                let output = {
                    let Some(state) = weak.upgrade() else {
                        return;
                    };
                    let Ok(mut s) = state.try_borrow_mut() else {
                        return;
                    };
                    s.pump()
                };
                // Deliver callbacks after releasing the RefCell borrow so the UI can freely
                // re-enter WebEngine methods from its event handler.
                for (cb, result) in output.scripts {
                    cb(result);
                }
                for event in output.events {
                    (on_event)(event);
                }
            });
        }

        Ok(Self {
            state,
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
        let tab_id = state.next_tab_id;
        state.next_tab_id += 1;

        let surface = CefSurfaceConfig {
            initial_url: url.to_string(),
            initial_size: state.viewport_size,
            scale_factor: state.scale_factor,
            prefer_accelerated: matches!(resolve_frame_transfer(), FrameTransfer::PreferGpu | FrameTransfer::GpuOnly),
            ..CefSurfaceConfig::default()
        };
        let producer_result = create_producer(&state.runtime, surface);
        let mut producer = match producer_result {
            Ok(p) => p,
            Err(err) => {
                eprintln!("nitium-webview-cef: failed to create tab {tab_id}: {err}");
                return tab_id;
            }
        };

        let should_activate = activate || state.active.is_none();
        let _ = producer.set_visible(should_activate);

        if should_activate {
            if let Some(prev) = state.active_tab_mut() {
                let _ = prev.producer.set_visible(false);
            }
            state.active = Some(tab_id);
        }

        state.tabs.insert(
            tab_id,
            CefTab {
                producer,
                can_go_back: false,
                can_go_forward: false,
                received_first_frame: false,
            },
        );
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
            let _ = next.producer.set_scale_factor(scale);
            let _ = next.producer.resize(size);
            let _ = next.producer.set_visible(true);
            let _ = next.producer.request_repaint();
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

    fn set_theme(&self, _dark_mode: bool) {
        // Phase 2: forward preferred color scheme via CDP Emulation.setEmulatedMedia.
    }

    fn resize(&self, physical_width: f32, physical_height: f32, scale_factor: f32) {
        let mut state = self.state.borrow_mut();
        let size = PhysicalSize::new(
            physical_width.max(1.0) as u32,
            physical_height.max(1.0) as u32,
        );
        state.viewport_size = size;
        state.scale_factor = scale_factor;
        if let Some(tab) = state.active_tab_mut() {
            let _ = tab.producer.set_scale_factor(scale_factor);
            let _ = tab.producer.resize(size);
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
            let _ = tab.producer.send_mouse_input(cef_event);
        }
    }

    fn handle_key_event(&self, event: &KeyEvent, is_pressed: bool) {
        let mut state = self.state.borrow_mut();
        let buttons = state.buttons;
        let cef_events = key_to_cef(event, is_pressed, &buttons);
        if let Some(tab) = state.active_tab_mut() {
            for ev in cef_events {
                let _ = tab.producer.send_keyboard_input(ev);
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
