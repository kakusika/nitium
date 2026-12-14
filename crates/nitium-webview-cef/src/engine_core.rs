//! Transport-agnostic CEF engine core shared by the Linux out-of-process host (`host.rs`)
//! and the in-process backend (`browser.rs`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use nitium_webview::controls::TabId;
use welding::{
    CefRuntime, CefRuntimeConfig, CefSurfaceConfig, CefSurfaceEvent, CefSurfaceProducer,
    ContextMenuTarget, NativeFrame, NavigationEvent, PlatformCefConfig, PlatformCefProducer,
    WebRequestId,
};

use nitium_adblock::{AdBlocker, AdblockManager};
use crate::input::cursor_to_css;
use crate::ipc::{HostCommand, HostEvent, IpcContextAction, IpcEditAction, IpcImeAction};
use crate::scripts::{
    IME_FOCUS_PROBE_JS, build_cosmetic_css_js, build_paste_js, clipboard_copy_js, clipboard_cut_js,
    format_auth_dialog, format_permission_message, parse_ime_probe_rect,
};
use crate::{resolve_cef_path, resolve_sandbox_mode};

/// Receives discrete browser events and rendered frames produced by [`CefEngineCore`].
/// Returning `false` signals that the transport has closed and the engine should stop.
pub(crate) trait EventSink {
    fn emit(&mut self, event: HostEvent) -> bool;
    fn emit_frame(&mut self, window: u32, frame: NativeFrame) -> bool;
}

/// Initialization parameters for [`CefEngineCore`].
pub(crate) struct CefEngineInit {
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub frame_rate: u32,
    pub dark_mode: bool,
    pub profile_dir: Option<PathBuf>,
    pub adblock_dir: Option<PathBuf>,
    pub download_dir: Option<PathBuf>,
}

struct CefTab {
    producer: PlatformCefProducer,
    current_url: String,
    applied_size: PhysicalSize<u32>,
    applied_scale: f32,
    applied_frame_rate: u32,
    can_go_back: bool,
    can_go_forward: bool,
    received_first_frame: bool,
    last_ime_rect: Option<[f32; 4]>,
    ime_probe_delay: u8,
    pending_ime_probe: Option<WebRequestId>,
    last_media_state: Option<(bool, bool, Option<String>)>,
}

/// Owns the [`CefRuntime`], open tab producers, adblock filters, and CDP/script bookkeeping.
pub(crate) struct CefEngineCore {
    runtime: CefRuntime,
    request_filter: Option<welding::surface::RequestFilter>,
    cosmetic_blocker: Option<AdBlocker>,
    tabs: HashMap<TabId, CefTab>,
    closing_tabs: Vec<PlatformCefProducer>,
    /// Active tab per browser window ID.
    active_by_window: HashMap<u32, TabId>,
    /// Owning window ID per tab.
    tab_window: HashMap<TabId, u32>,
    /// Viewport size and scale factor per window ID.
    viewport_by_window: HashMap<u32, (PhysicalSize<u32>, f32)>,
    next_page_tab_id: TabId,
    next_cdp_id: u64,
    next_internal_req_id: u64,
    default_viewport_size: PhysicalSize<u32>,
    default_scale_factor: f32,
    frame_rate: u32,
    dark_mode: bool,
    user_data_dir: Option<PathBuf>,
    download_dir: Option<PathBuf>,
    script_req_map: HashMap<WebRequestId, u64>,
    clipboard_req_ids: HashSet<WebRequestId>,
    media_req_ids: HashMap<WebRequestId, bool>,
    last_media_probe: Instant,
}

impl CefEngineCore {
    pub(crate) fn initialize(init: CefEngineInit) -> Result<Self, String> {
        let cef_path = resolve_cef_path()?;
        let sandbox = resolve_sandbox_mode();

        let mut rt_config = CefRuntimeConfig::new(&cef_path, sandbox);
        rt_config.command_line_switches = default_cef_switches();

        let cef_root = std::env::var_os("NITIUM_CEF_PROFILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| init.profile_dir.map(|d| d.join("cef")))
            .map(|dir| {
                if dir.is_absolute() {
                    dir
                } else {
                    std::env::current_dir().map_or(dir.clone(), |cwd| cwd.join(dir))
                }
            });
        let user_data_dir = cef_root.as_ref().map(|root| root.join("default"));
        if let Some(root) = cef_root {
            let _ = std::fs::create_dir_all(&root);
            if let Some(ud) = user_data_dir.as_ref() {
                let _ = std::fs::create_dir_all(ud);
            }
            rt_config.cache_path = Some(root);
        }

        let runtime = CefRuntime::initialize(rt_config)
            .map_err(|err| format!("CEF initialization failed: {err}"))?;

        let download_dir = init.download_dir.or_else(dirs::download_dir).or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|cwd| cwd.join(".cache").join("downloads"))
        });
        if let Some(dir) = download_dir.as_ref() {
            let _ = std::fs::create_dir_all(dir);
        }

        let (request_filter, cosmetic_blocker) = init_adblock(init.adblock_dir);

        let default_viewport_size = PhysicalSize::new(init.width.max(1), init.height.max(1));
        let mut viewport_by_window = HashMap::new();
        viewport_by_window.insert(0, (default_viewport_size, init.scale_factor));

        Ok(Self {
            runtime,
            request_filter,
            cosmetic_blocker,
            tabs: HashMap::new(),
            closing_tabs: Vec::new(),
            active_by_window: HashMap::new(),
            tab_window: HashMap::new(),
            viewport_by_window,
            // High range for page-initiated tabs (`window.open`) so IDs never collide
            // with UI-allocated TabIds (`1, 2, 3, ...`).
            next_page_tab_id: 500_000,
            next_cdp_id: 1,
            next_internal_req_id: 1,
            default_viewport_size,
            default_scale_factor: init.scale_factor,
            frame_rate: init.frame_rate.clamp(30, 240),
            dark_mode: init.dark_mode,
            user_data_dir,
            download_dir,
            script_req_map: HashMap::new(),
            clipboard_req_ids: HashSet::new(),
            media_req_ids: HashMap::new(),
            last_media_probe: Instant::now(),
        })
    }

    pub(crate) fn base_frame_rate(&self) -> u32 {
        self.frame_rate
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

    fn viewport_for(&self, window: u32) -> (PhysicalSize<u32>, f32) {
        self.viewport_by_window
            .get(&window)
            .copied()
            .unwrap_or((self.default_viewport_size, self.default_scale_factor))
    }

    fn is_active_tab(&self, tab_id: TabId) -> bool {
        self.active_by_window.values().any(|&id| id == tab_id)
    }

    fn active_tab_for(&self, window: u32) -> Option<TabId> {
        self.active_by_window.get(&window).copied()
    }

    fn create_tab(
        &mut self,
        window: u32,
        tab_id: TabId,
        url: &str,
        visible: bool,
    ) -> Result<(), String> {
        let (initial_size, initial_scale) = self.viewport_for(window);
        #[cfg(target_os = "linux")]
        let transfer = match std::env::var("NITIUM_CEF_TRANSFER").ok().as_deref() {
            Some("cpu") => welding::FrameTransfer::CpuOnly,
            Some("gpu") => welding::FrameTransfer::GpuOnly,
            _ => welding::FrameTransfer::PreferGpu,
        };
        #[cfg(target_os = "linux")]
        let prefer_accelerated = transfer != welding::FrameTransfer::CpuOnly;
        #[cfg(not(target_os = "linux"))]
        let prefer_accelerated = true;

        let surface = CefSurfaceConfig {
            initial_url: url.to_string(),
            initial_size,
            scale_factor: initial_scale,
            frame_rate: self.frame_rate,
            prefer_accelerated,
            user_data_dir: self.user_data_dir.clone(),
            devtools_protocol: true,
            handle_permission_requests: true,
            handle_auth_challenges: true,
            download_dir: self.download_dir.clone(),
            request_filter: self.request_filter.clone(),
            ..CefSurfaceConfig::default()
        };

        #[cfg(target_os = "linux")]
        let mut producer = {
            let options = welding::linux_cef::LinuxFrameOptions {
                transfer,
                render_node: None,
            };
            welding::linux_cef::LinuxCefProducer::new_with_frame_options(
                &self.runtime,
                PlatformCefConfig { surface },
                options,
            )
            .map_err(|err| format!("failed to create tab {tab_id}: {err}"))?
        };
        #[cfg(not(target_os = "linux"))]
        let mut producer = PlatformCefProducer::new(&self.runtime, PlatformCefConfig { surface })
            .map_err(|err| format!("failed to create tab {tab_id}: {err}"))?;

        let _ = producer.set_visible(visible);

        self.tabs.insert(
            tab_id,
            CefTab {
                producer,
                current_url: url.to_string(),
                applied_size: initial_size,
                applied_scale: initial_scale,
                applied_frame_rate: self.frame_rate,
                can_go_back: false,
                can_go_forward: false,
                received_first_frame: false,
                last_ime_rect: None,
                ime_probe_delay: 0,
                pending_ime_probe: None,
                last_media_state: None,
            },
        );
        self.tab_window.insert(tab_id, window);
        self.apply_theme_to_tab(tab_id);
        Ok(())
    }

    fn open_page_tab(&mut self, window: u32, url: &str, sink: &mut impl EventSink) {
        let tab_id = self.next_page_tab_id;
        self.next_page_tab_id += 1;
        match self.create_tab(window, tab_id, url, false) {
            Ok(()) => {
                let _ = sink.emit(HostEvent::TabOpened {
                    window,
                    tab: tab_id,
                    url: url.to_string(),
                });
            }
            Err(err) => eprintln!("nitium-cef: {err}"),
        }
    }

    fn active_tab_mut_for(&mut self, window: u32) -> Option<&mut CefTab> {
        let id = self.active_by_window.get(&window).copied()?;
        self.tabs.get_mut(&id)
    }

    fn request_clipboard_script(&mut self, tab_id: TabId, script: &str) {
        let req_id = WebRequestId::new(self.next_internal_req_id);
        self.next_internal_req_id += 1;
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            if tab.producer.request_script_result(req_id, script).is_ok() {
                self.clipboard_req_ids.insert(req_id);
            }
        }
    }

    fn paste_into_tab(&mut self, tab_id: TabId, text: &str) {
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            let script = build_paste_js(text);
            let _ = tab.producer.execute_script(&script, "nitium://clipboard");
        }
    }

    fn inject_cosmetic_css(&mut self, tab_id: TabId, url: &str) {
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return;
        }
        let Some(css) = self
            .cosmetic_blocker
            .as_mut()
            .and_then(|blocker| blocker.cosmetic_css_for_url(url))
        else {
            return;
        };
        let Some(script) = build_cosmetic_css_js(&css) else {
            return;
        };
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            let _ = tab
                .producer
                .execute_script(&script, "nitium://adblock-cosmetic");
        }
    }

    pub(crate) fn sync_active_frame_rate(&mut self, target: u32) {
        let active_ids: Vec<TabId> = self.active_by_window.values().copied().collect();
        for tab_id in active_ids {
            if let Some(tab) = self.tabs.get_mut(&tab_id)
                && tab.applied_frame_rate != target
            {
                let _ = tab.producer.set_frame_rate(target);
                tab.applied_frame_rate = target;
            }
        }
    }

    fn hide_active_tab_for(&mut self, window: u32) {
        let base = self.frame_rate;
        if let Some(prev) = self.active_tab_mut_for(window) {
            if prev.applied_frame_rate != base {
                let _ = prev.producer.set_frame_rate(base);
                prev.applied_frame_rate = base;
            }
            let _ = prev.producer.set_visible(false);
        }
    }

    fn apply_viewport_to_tab(tab: &mut CefTab, size: PhysicalSize<u32>, scale: f32) {
        if (tab.applied_scale - scale).abs() > f32::EPSILON {
            tab.applied_scale = scale;
            tab.applied_size = size;
            let _ = tab.producer.set_scale_factor(scale);
            let _ = tab.producer.resize(size);
        } else if tab.applied_size != size {
            tab.applied_size = size;
            let _ = tab.producer.resize(size);
        }
    }

    /// Processes a single [`HostCommand`]. Returns `false` on [`HostCommand::Shutdown`].
    pub(crate) fn handle_command(&mut self, cmd: HostCommand, sink: &mut impl EventSink) -> bool {
        match cmd {
            HostCommand::Init { .. } => {}
            HostCommand::OpenTab {
                window,
                tab,
                url,
                activate,
            } => {
                let should_activate = activate || !self.active_by_window.contains_key(&window);
                if let Err(err) = self.create_tab(window, tab, &url, should_activate) {
                    eprintln!("nitium-cef: {err}");
                    return true;
                }
                if should_activate {
                    self.hide_active_tab_for(window);
                    self.active_by_window.insert(window, tab);
                    if let Some(active) = self.tabs.get_mut(&tab) {
                        let _ = active.producer.move_focus(welding::FocusDirection::Forward);
                    }
                }
            }
            HostCommand::CloseTab { tab } => {
                if let Some(mut removed) = self.tabs.remove(&tab) {
                    let _ = removed.producer.close();
                    self.closing_tabs.push(removed.producer);
                }
                if let Some(window) = self.tab_window.remove(&tab)
                    && self.active_by_window.get(&window).copied() == Some(tab)
                {
                    self.active_by_window.remove(&window);
                }
            }
            HostCommand::ActivateTab { window, tab } => {
                if self.active_by_window.get(&window).copied() == Some(tab)
                    || !self.tabs.contains_key(&tab)
                {
                    return true;
                }
                self.hide_active_tab_for(window);
                if let Some(old_window) = self.tab_window.insert(tab, window)
                    && old_window != window
                    && self.active_by_window.get(&old_window).copied() == Some(tab)
                {
                    self.active_by_window.remove(&old_window);
                }
                self.active_by_window.insert(window, tab);
                let (size, scale) = self.viewport_for(window);
                if let Some(next) = self.tabs.get_mut(&tab) {
                    Self::apply_viewport_to_tab(next, size, scale);
                    let _ = next.producer.set_visible(true);
                    let _ = next.producer.move_focus(welding::FocusDirection::Forward);
                    let _ = next.producer.request_repaint();
                    next.last_ime_rect = None;
                    next.ime_probe_delay = 2;
                    let zoom = 1.2_f64.powf(next.producer.zoom_level()) as f32;
                    let _ = sink.emit(HostEvent::Zoom { window, zoom });
                }
            }
            HostCommand::CloseWindow { window } => {
                self.active_by_window.remove(&window);
                self.viewport_by_window.remove(&window);
                let owned: Vec<TabId> = self
                    .tab_window
                    .iter()
                    .filter_map(|(&tab_id, &w)| (w == window).then_some(tab_id))
                    .collect();
                for tab_id in owned {
                    self.tab_window.remove(&tab_id);
                    if let Some(mut removed) = self.tabs.remove(&tab_id) {
                        let _ = removed.producer.close();
                        self.closing_tabs.push(removed.producer);
                    }
                }
            }
            HostCommand::LoadUrl { window, url } => {
                if let Some(tab) = self.active_tab_mut_for(window) {
                    let _ = tab.producer.navigate_to_url(&url);
                }
            }
            HostCommand::GoBack { window } => {
                if let Some(tab) = self.active_tab_mut_for(window) {
                    let _ = tab.producer.go_back();
                }
            }
            HostCommand::GoForward { window } => {
                if let Some(tab) = self.active_tab_mut_for(window) {
                    let _ = tab.producer.go_forward();
                }
            }
            HostCommand::Reload { window } => {
                if let Some(tab) = self.active_tab_mut_for(window) {
                    let _ = tab.producer.reload();
                }
            }
            HostCommand::SetTheme { dark_mode } => {
                if self.dark_mode != dark_mode {
                    self.dark_mode = dark_mode;
                    let ids: Vec<TabId> = self.tabs.keys().copied().collect();
                    for id in ids {
                        self.apply_theme_to_tab(id);
                    }
                }
            }
            HostCommand::Resize {
                window,
                width,
                height,
                scale_factor,
            } => {
                let size = PhysicalSize::new(width.max(1), height.max(1));
                self.viewport_by_window.insert(window, (size, scale_factor));
                if let Some(active_id) = self.active_tab_for(window)
                    && let Some(tab) = self.tabs.get_mut(&active_id)
                {
                    Self::apply_viewport_to_tab(tab, size, scale_factor);
                }
            }
            HostCommand::Mouse { window, event: ev } => {
                let is_press = matches!(ev.action, crate::ipc::IpcMouseAction::Pressed);
                let is_release = matches!(ev.action, crate::ipc::IpcMouseAction::Released);
                if let Some(tab) = self.active_tab_mut_for(window) {
                    if is_press {
                        let _ = tab.producer.move_focus(welding::FocusDirection::Forward);
                    }
                    let _ = tab.producer.send_mouse_input(ev.into());
                    if is_release {
                        tab.ime_probe_delay = 4;
                    }
                }
            }
            HostCommand::Key { window, event: ev } => {
                let may_move_focus = matches!(ev.kind, crate::ipc::IpcKeyKind::RawKeyDown)
                    && matches!(ev.windows_key_code, 0x09 | 0x0D | 0x1B);
                if let Some(tab) = self.active_tab_mut_for(window) {
                    let _ = tab.producer.send_keyboard_input(ev.into());
                    if may_move_focus {
                        tab.ime_probe_delay = 4;
                    }
                }
            }
            HostCommand::Ime { window, action } => {
                if let Some(tab) = self.active_tab_mut_for(window) {
                    match action {
                        IpcImeAction::Start => {}
                        IpcImeAction::Update(text) => {
                            let len = text.chars().count() as u32;
                            let _ = tab.producer.ime_set_composition(&text, (len, len));
                        }
                        IpcImeAction::End(text) => {
                            if text.is_empty() {
                                let _ = tab.producer.ime_cancel_composition();
                            } else {
                                let _ = tab.producer.ime_commit_text(&text);
                            }
                        }
                        IpcImeAction::Insert(text) => {
                            let _ = tab.producer.ime_commit_text(&text);
                        }
                    }
                }
            }
            HostCommand::ClipboardCopy { window } => {
                if let Some(tab_id) = self.active_tab_for(window) {
                    self.request_clipboard_script(tab_id, &clipboard_copy_js());
                }
            }
            HostCommand::ClipboardCut { window } => {
                if let Some(tab_id) = self.active_tab_for(window) {
                    self.request_clipboard_script(tab_id, &clipboard_cut_js());
                }
            }
            HostCommand::ClipboardPaste { window, text } => {
                if let Some(tab_id) = self.active_tab_for(window) {
                    self.paste_into_tab(tab_id, &text);
                }
            }
            HostCommand::EditAction { window, action } => {
                if let Some(tab) = self.active_tab_mut_for(window) {
                    match action {
                        IpcEditAction::SelectAll => {
                            let _ = tab.producer.select_all();
                        }
                        IpcEditAction::Undo => {
                            let _ = tab.producer.undo();
                        }
                        IpcEditAction::Redo => {
                            let _ = tab.producer.redo();
                        }
                    }
                }
            }
            HostCommand::SetZoom { window, zoom } => {
                let level = f64::from(zoom.max(0.1)).ln() / 1.2_f64.ln();
                if let Some(tab) = self.active_tab_mut_for(window) {
                    let _ = tab.producer.set_zoom_level(level);
                }
                let _ = sink.emit(HostEvent::Zoom { window, zoom });
            }
            HostCommand::EvaluateScript { window, id, script } => {
                let req_id = WebRequestId::new(self.next_internal_req_id);
                self.next_internal_req_id += 1;
                let accepted = self
                    .active_tab_mut_for(window)
                    .is_some_and(|tab| tab.producer.request_script_result(req_id, &script).is_ok());
                if accepted {
                    self.script_req_map.insert(req_id, id);
                } else {
                    let _ = sink.emit(HostEvent::ScriptResult { id, result: None });
                }
            }
            HostCommand::ClearBrowsingData => {
                let target_id = self
                    .active_by_window
                    .values()
                    .next()
                    .copied()
                    .or_else(|| self.tabs.keys().next().copied());
                if let Some(tab_id) = target_id {
                    let id1 = self.next_cdp_id;
                    let id2 = id1 + 1;
                    let id3 = id1 + 2;
                    self.next_cdp_id += 3;
                    if let Some(tab) = self.tabs.get_mut(&tab_id) {
                        let _ = tab.producer.delete_cookies(None, None);
                        let _ = tab.producer.send_devtools_message(&format!(
                            r#"{{"id":{id1},"method":"Network.clearBrowserCookies"}}"#
                        ));
                        let _ = tab.producer.send_devtools_message(&format!(
                            r#"{{"id":{id2},"method":"Network.clearBrowserCache"}}"#
                        ));
                        let _ = tab.producer.send_devtools_message(&format!(
                            r#"{{"id":{id3},"method":"Storage.clearDataForOrigin","params":{{"origin":"*","storageTypes":"all"}}}}"#
                        ));
                        let _ = tab.producer.flush_cookies();
                    }
                }
            }
            HostCommand::MenuAction { tab, action } => match action {
                IpcContextAction::OpenLinkInNewTab(url) => {
                    let window = self.tab_window.get(&tab).copied().unwrap_or(0);
                    self.open_page_tab(window, &url, sink);
                }
                IpcContextAction::CopyLink(url) => {
                    let _ = sink.emit(HostEvent::ClipboardWrite { text: url });
                }
                IpcContextAction::DownloadUrl(url) => {
                    if let Some(t) = self.tabs.get_mut(&tab) {
                        let _ = t.producer.start_download(&url);
                    }
                }
                IpcContextAction::CopySelection => {
                    self.request_clipboard_script(tab, &clipboard_copy_js());
                }
                IpcContextAction::CutSelection => {
                    self.request_clipboard_script(tab, &clipboard_cut_js());
                }
                IpcContextAction::PasteClipboard => {}
                IpcContextAction::SelectAll => {
                    if let Some(t) = self.tabs.get_mut(&tab) {
                        let _ = t.producer.select_all();
                    }
                }
                IpcContextAction::Back => {
                    if let Some(t) = self.tabs.get_mut(&tab) {
                        let _ = t.producer.go_back();
                    }
                }
                IpcContextAction::Forward => {
                    if let Some(t) = self.tabs.get_mut(&tab) {
                        let _ = t.producer.go_forward();
                    }
                }
                IpcContextAction::Reload => {
                    if let Some(t) = self.tabs.get_mut(&tab) {
                        let _ = t.producer.reload();
                    }
                }
            },
            HostCommand::PermissionResponse { tab, id, allow } => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    if allow {
                        let _ = t.producer.grant_permission(id);
                    } else {
                        let _ = t.producer.deny_permission(id);
                    }
                }
            }
            HostCommand::AuthResponse {
                tab,
                id,
                credentials,
            } => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    if let Some((user, pass)) = credentials {
                        let _ = t.producer.answer_auth(id, &user, &pass);
                    } else {
                        let _ = t.producer.cancel_auth(id);
                    }
                }
            }
            HostCommand::CancelDownload { tab, id } => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    let _ = t.producer.cancel_download(id);
                }
            }
            HostCommand::PauseDownload { tab, id } => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    let _ = t.producer.pause_download(id);
                }
            }
            HostCommand::ResumeDownload { tab, id } => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    let _ = t.producer.resume_download(id);
                }
            }
            HostCommand::SetDownloadDir { dir } => {
                let resolved = dir.or_else(dirs::download_dir).or_else(|| {
                    std::env::current_dir()
                        .ok()
                        .map(|cwd| cwd.join(".cache").join("downloads"))
                });
                if let Some(d) = resolved.as_ref() {
                    let _ = std::fs::create_dir_all(d);
                }
                self.download_dir = resolved;
            }
            HostCommand::SetTabMuted { tab, muted } => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    let _ = t.producer.set_audio_muted(muted);
                }
            }
            HostCommand::ToggleTabMedia { tab } => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    let req_id = WebRequestId::new(self.next_internal_req_id);
                    self.next_internal_req_id += 1;
                    if t.producer
                        .request_script_result(req_id, MEDIA_TOGGLE_JS)
                        .is_ok()
                    {
                        self.media_req_ids.insert(req_id, true);
                    }
                }
            }
            HostCommand::AdoptTab { window, tab } => {
                if self.tabs.contains_key(&tab) {
                    if let Some(old_window) = self.tab_window.get(&tab).copied()
                        && old_window != window
                        && self.active_by_window.get(&old_window) == Some(&tab)
                    {
                        self.active_by_window.remove(&old_window);
                    }
                    self.tab_window.insert(tab, window);
                    // Keep the adopted tab hidden in the background so the surviving window's
                    // currently visible page is untouched while audio continues seamlessly.
                    if self.active_by_window.get(&window) != Some(&tab)
                        && let Some(t) = self.tabs.get_mut(&tab)
                    {
                        let _ = t.producer.set_visible(false);
                    }
                }
            }
            HostCommand::ProbeMediaStates => {
                for t in self.tabs.values_mut() {
                    let req_id = WebRequestId::new(self.next_internal_req_id);
                    self.next_internal_req_id += 1;
                    if t.producer
                        .request_script_result(req_id, MEDIA_PROBE_JS)
                        .is_ok()
                    {
                        self.media_req_ids.insert(req_id, true);
                    }
                }
                self.last_media_probe = Instant::now();
            }
            HostCommand::Shutdown => return false,
        }
        true
    }

    /// Pumps CEF once, drains all tab events and active frames into `sink`.
    /// Returns `(keep_running, emitted_frame_size)`.
    pub(crate) fn tick(&mut self, sink: &mut impl EventSink) -> (bool, Option<(u32, u32)>) {
        self.runtime.do_message_loop_work();
        self.closing_tabs.retain(|p| !p.is_closed());

        // Periodically probe live tabs for media playback state so speaker icons,
        // the Media Controller indicator dot, and window-close tab adoption stay up to date
        // without requiring a manual refresh. Results are diff-gated so IPC is only emitted
        // when a tab's media state actually changes.
        if !self.tabs.is_empty()
            && self.media_req_ids.is_empty()
            && self.last_media_probe.elapsed() >= Duration::from_secs(2)
        {
            self.last_media_probe = Instant::now();
            for t in self.tabs.values_mut() {
                let req_id = WebRequestId::new(self.next_internal_req_id);
                self.next_internal_req_id += 1;
                if t.producer
                    .request_script_result(req_id, MEDIA_PROBE_JS)
                    .is_ok()
                {
                    self.media_req_ids.insert(req_id, false);
                }
            }
        }

        let mut new_window_urls: Vec<(u32, String)> = Vec::new();
        let mut cosmetic_injections: Vec<(TabId, String)> = Vec::new();
        let mut emitted_frame: Option<(u32, u32)> = None;
        let tab_ids: Vec<TabId> = self.tabs.keys().copied().collect();

        for tab_id in tab_ids {
            let tab_is_active = self.is_active_tab(tab_id);
            let owner_window = self.tab_window.get(&tab_id).copied().unwrap_or(0);
            let (_, window_scale) = self.viewport_for(owner_window);
            let Some(tab) = self.tabs.get_mut(&tab_id) else {
                continue;
            };

            // Drain any CDP command responses so welding's bounded queue never fills.
            while tab.producer.poll_devtools_message().is_some() {}

            let mut tab_events = Vec::new();
            let mut cancel_drags: Vec<(i32, i32)> = Vec::new();
            while let Some(ev) = tab.producer.poll_web_event() {
                match ev {
                    CefSurfaceEvent::Navigation(nav) => match nav {
                        NavigationEvent::AddressChanged { url } => {
                            tab.current_url = url.clone();
                            cosmetic_injections.push((tab_id, url.clone()));
                            tab_events.push(HostEvent::Url { tab: tab_id, url });
                        }
                        NavigationEvent::TitleChanged { title } => {
                            let title = (!title.is_empty()).then_some(title);
                            tab_events.push(HostEvent::Title { tab: tab_id, title });
                        }
                        NavigationEvent::LoadStart { .. } => {
                            tab_events.push(HostEvent::Loading {
                                tab: tab_id,
                                loading: true,
                            });
                        }
                        NavigationEvent::LoadEnd { .. } => {
                            tab_events.push(HostEvent::Loading {
                                tab: tab_id,
                                loading: false,
                            });
                            if !tab.current_url.is_empty() {
                                cosmetic_injections.push((tab_id, tab.current_url.clone()));
                            }
                            if tab_is_active {
                                tab.ime_probe_delay = 3;
                            }
                        }
                        NavigationEvent::LoadError { .. } => {
                            tab_events.push(HostEvent::Loading {
                                tab: tab_id,
                                loading: false,
                            });
                            if tab_is_active {
                                tab.ime_probe_delay = 3;
                            }
                        }
                        NavigationEvent::NewWindowRequested { url, .. } => {
                            if !url.is_empty() {
                                new_window_urls.push((owner_window, url));
                            }
                        }
                        NavigationEvent::ContextMenuRequested {
                            targets,
                            link_url,
                            source_url,
                            selection_text,
                            ..
                        } => {
                            let media_url = if targets.contains(&ContextMenuTarget::Media) {
                                source_url
                            } else {
                                String::new()
                            };
                            tab_events.push(HostEvent::ContextMenu {
                                tab: tab_id,
                                editable: targets.contains(&ContextMenuTarget::Editable),
                                link_url,
                                media_url,
                                selection_text,
                                can_go_back: tab.producer.can_go_back(),
                                can_go_forward: tab.producer.can_go_forward(),
                            });
                        }
                        NavigationEvent::PermissionRequested {
                            id,
                            origin,
                            permissions,
                            ..
                        } => {
                            let message = format_permission_message(&permissions);
                            tab_events.push(HostEvent::PermissionRequested {
                                tab: tab_id,
                                id,
                                origin,
                                message,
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
                            let (origin, message) = format_auth_dialog(host, port, &realm, is_proxy);
                            tab_events.push(HostEvent::AuthChallenged {
                                tab: tab_id,
                                id,
                                origin,
                                message,
                            });
                        }
                        NavigationEvent::DownloadStarted {
                            id,
                            url,
                            suggested_filename,
                            destination_path,
                            total_bytes_expected,
                        } => {
                            tab_events.push(HostEvent::DownloadStarted {
                                tab: tab_id,
                                id,
                                url,
                                filename: suggested_filename,
                                path: destination_path,
                                total_bytes: total_bytes_expected,
                            });
                        }
                        NavigationEvent::DownloadProgress {
                            id,
                            bytes_received,
                            total_bytes_expected,
                        } => {
                            tab_events.push(HostEvent::DownloadProgress {
                                tab: tab_id,
                                id,
                                received_bytes: bytes_received,
                                total_bytes: total_bytes_expected,
                            });
                        }
                        NavigationEvent::DownloadFinished {
                            id,
                            destination_path,
                            error,
                        } => {
                            tab_events.push(HostEvent::DownloadFinished {
                                tab: tab_id,
                                id,
                                path: destination_path,
                                error,
                            });
                        }
                        NavigationEvent::DownloadCancelled { id, .. } => {
                            tab_events.push(HostEvent::DownloadCancelled { tab: tab_id, id });
                        }
                        NavigationEvent::DragStarted { x, y, .. } => {
                            // Native OS drag loop is not wired yet; immediately finish the
                            // drag source with NONE so CEF does not stay stuck in dragging
                            // state and ignore all subsequent input.
                            cancel_drags.push((x, y));
                        }
                        _ => {}
                    },
                    CefSurfaceEvent::ScriptCompleted { id, result } => {
                        if tab.pending_ime_probe == Some(id) {
                            tab.pending_ime_probe = None;
                            if tab_is_active {
                                let field = result
                                    .ok()
                                    .and_then(|json| parse_ime_probe_rect(&json, window_scale));
                                if tab.last_ime_rect != field {
                                    tab.last_ime_rect = field;
                                    tab_events.push(HostEvent::InputMethod { tab: tab_id, field });
                                }
                            }
                        } else if self.clipboard_req_ids.remove(&id) {
                            if let Ok(json) = result {
                                if let Ok(text) = serde_json::from_str::<String>(&json) {
                                    if !text.is_empty() {
                                        tab_events.push(HostEvent::ClipboardWrite { text });
                                    }
                                }
                            }
                        } else if let Some(force_emit) = self.media_req_ids.remove(&id) {
                            if let Ok(json) = result
                                && let Some(state) = parse_media_state(&json)
                            {
                                let changed = tab.last_media_state.as_ref() != Some(&state);
                                if force_emit || changed {
                                    tab.last_media_state = Some(state.clone());
                                    let (playing, has_media, title) = state;
                                    tab_events.push(HostEvent::MediaState {
                                        tab: tab_id,
                                        playing,
                                        has_media,
                                        title,
                                    });
                                }
                            }
                        } else if let Some(caller_id) = self.script_req_map.remove(&id) {
                            tab_events.push(HostEvent::ScriptResult {
                                id: caller_id,
                                result: result.ok(),
                            });
                        }
                    }
                    CefSurfaceEvent::Favicon {
                        width,
                        height,
                        rgba,
                    } => {
                        tab_events.push(HostEvent::Favicon {
                            tab: tab_id,
                            width,
                            height,
                            rgba,
                        });
                    }
                    CefSurfaceEvent::ProducerFailed { message } => {
                        eprintln!("nitium-cef: tab {tab_id} producer failed: {message}");
                    }
                    _ => {}
                }
            }

            for (x, y) in cancel_drags {
                let _ = tab
                    .producer
                    .finish_drag_source(x, y, welding::DragOperations::NONE);
            }

            let can_go_back = tab.producer.can_go_back();
            let can_go_forward = tab.producer.can_go_forward();
            if can_go_back != tab.can_go_back || can_go_forward != tab.can_go_forward {
                tab.can_go_back = can_go_back;
                tab.can_go_forward = can_go_forward;
                tab_events.push(HostEvent::History {
                    tab: tab_id,
                    can_go_back,
                    can_go_forward,
                });
            }

            let mut frame_to_send: Option<NativeFrame> = None;

            if tab_is_active {
                if let Some(cursor) = tab.producer.poll_cursor_shape() {
                    tab_events.push(HostEvent::Cursor {
                        tab: tab_id,
                        cursor: cursor_to_css(&cursor).to_string(),
                    });
                }

                if tab.ime_probe_delay > 0 {
                    tab.ime_probe_delay -= 1;
                    if tab.ime_probe_delay == 0 && tab.pending_ime_probe.is_none() {
                        let req_id = WebRequestId::new(self.next_internal_req_id);
                        self.next_internal_req_id += 1;
                        if tab
                            .producer
                            .request_script_result(req_id, IME_FOCUS_PROBE_JS)
                            .is_ok()
                        {
                            tab.pending_ime_probe = Some(req_id);
                        }
                    }
                }

                if let Some(ime) = tab.producer.poll_ime_composition() {
                    let rect = [
                        ime.bounds.x as f32,
                        ime.bounds.y as f32,
                        ime.bounds.width.max(1) as f32,
                        ime.bounds.height.max(1) as f32,
                    ];
                    if tab.last_ime_rect != Some(rect) {
                        tab.last_ime_rect = Some(rect);
                        tab_events.push(HostEvent::InputMethod {
                            tab: tab_id,
                            field: Some(rect),
                        });
                    }
                }

                match tab.producer.try_acquire_native_frame() {
                    Ok(Some(frame)) => {
                        if !tab.received_first_frame {
                            tab.received_first_frame = true;
                            let sz = frame.size();
                            eprintln!(
                                "nitium-cef: tab {tab_id} first frame ({}x{}, {:?}, {:?})",
                                sz.width,
                                sz.height,
                                frame.kind(),
                                frame.format()
                            );
                        }
                        frame_to_send = Some(frame);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        eprintln!("nitium-cef: acquire frame error: {err}");
                    }
                }
            }

            for ev in tab_events {
                if !sink.emit(ev) {
                    return (false, emitted_frame);
                }
            }
            if let Some(frame) = frame_to_send {
                let sz = frame.size();
                if !sink.emit_frame(owner_window, frame) {
                    return (false, emitted_frame);
                }
                emitted_frame = Some((sz.width, sz.height));
            }
        }

        for (tab_id, url) in cosmetic_injections {
            self.inject_cosmetic_css(tab_id, &url);
        }
        for (window, url) in new_window_urls {
            self.open_page_tab(window, &url, sink);
        }
        (true, emitted_frame)
    }

    pub(crate) fn shutdown(&mut self) {
        let target_id = self
            .active_by_window
            .values()
            .next()
            .copied()
            .or_else(|| self.tabs.keys().next().copied());
        if let Some(tab) = target_id.and_then(|id| self.tabs.get_mut(&id)) {
            let _ = tab.producer.flush_cookies();
        }
        let tabs: Vec<CefTab> = self.tabs.drain().map(|(_, t)| t).collect();
        for mut tab in tabs {
            let _ = tab.producer.close();
            self.closing_tabs.push(tab.producer);
        }
        for _ in 0..50 {
            self.runtime.do_message_loop_work();
            self.closing_tabs.retain(|p| !p.is_closed());
            if self.closing_tabs.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.closing_tabs.clear();
    }
}

const MEDIA_PROBE_JS: &str = r#"(() => {
  const els = Array.from(document.querySelectorAll('video, audio'));
  const playing = els.some(m => !m.paused && !m.ended && m.readyState > 0);
  const hasMedia = playing || els.some(m => m.readyState > 0 || !!(m.currentSrc || m.src));
  const title = (navigator.mediaSession && navigator.mediaSession.metadata && navigator.mediaSession.metadata.title) || '';
  return JSON.stringify({ playing, hasMedia, title });
})()"#;

const MEDIA_TOGGLE_JS: &str = r#"(() => {
  const els = Array.from(document.querySelectorAll('video, audio'));
  const active = els.filter(m => !m.paused && !m.ended);
  let playing = false;
  if (active.length > 0) {
    active.forEach(m => m.pause());
    playing = false;
  } else if (els.length > 0) {
    const target = els.find(m => m.readyState > 0) || els[0];
    const p = target.play();
    if (p && p.catch) p.catch(() => {});
    playing = true;
  }
  const hasMedia = playing || els.some(m => m.readyState > 0 || !!(m.currentSrc || m.src));
  const title = (navigator.mediaSession && navigator.mediaSession.metadata && navigator.mediaSession.metadata.title) || '';
  return JSON.stringify({ playing, hasMedia, title });
})()"#;

fn parse_media_state(raw: &str) -> Option<(bool, bool, Option<String>)> {
    // CDP Runtime.evaluate returns a JSON-encoded string when JS returns JSON.stringify(...).
    let inner: String = serde_json::from_str(raw).ok()?;
    let val: serde_json::Value = serde_json::from_str(&inner).ok()?;
    let playing = val.get("playing")?.as_bool()?;
    let has_media = val
        .get("hasMedia")
        .and_then(|v| v.as_bool())
        .unwrap_or(playing);
    let title = val
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((playing, has_media, title))
}

/// Chromium switches that trim unused browser-chrome background services and
/// cap disk cache growth for embedded CEF usage.
fn default_cef_switches() -> Vec<(String, Option<String>)> {
    let mut switches = vec![
        ("disable-background-networking".into(), None),
        ("disable-component-update".into(), None),
        ("disable-default-apps".into(), None),
        ("disable-domain-reliability".into(), None),
        ("disable-sync".into(), None),
        ("disable-translate".into(), None),
        ("metrics-recording-only".into(), None),
        ("no-first-run".into(), None),
        ("disk-cache-size".into(), Some((100 * 1024 * 1024).to_string())),
        ("enable-features".into(), Some("BackForwardCache".into())),
    ];
    if let Ok(path) = std::env::var("NITIUM_NET_LOG")
        && !path.is_empty()
    {
        switches.push(("log-net-log".into(), Some(path)));
        switches.push(("net-log-capture-mode".into(), Some("Default".into())));
    }
    switches
}

fn init_adblock(adblock_dir: Option<PathBuf>) -> (Option<welding::surface::RequestFilter>, Option<AdBlocker>) {
    let adblock_enabled = !std::env::var("NITIUM_ADBLOCK")
        .map(|v| v == "0" || v.eq_ignore_ascii_case("false"))
        .unwrap_or(false);
    if !adblock_enabled {
        return (None, None);
    }
    let adblock_dir = std::env::var_os("NITIUM_PROFILE_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("adblock"))
        .or(adblock_dir);
    let adblock_mgr = AdblockManager::start(adblock_dir);
    let mgr_io = Arc::clone(&adblock_mgr);
    thread_local! {
        static IO_ADBLOCKER: RefCell<Option<AdBlocker>> = const { RefCell::new(None) };
    }
    let filter: welding::surface::RequestFilter =
        Arc::new(move |url, initiator, resource_type, method| {
            IO_ADBLOCKER.with(|cell| {
                let mut guard = cell.borrow_mut();
                let blocker =
                    guard.get_or_insert_with(|| AdBlocker::from_manager(Arc::clone(&mgr_io)));
                blocker.should_block(url, initiator, resource_type, method)
            })
        });
    let cosmetic = AdBlocker::from_manager(adblock_mgr);
    (Some(filter), Some(cosmetic))
}
