//! Out-of-process CEF host (`nitium --cef-host <fd>`).
//!
//! Runs CEF in its own dedicated process so `cef::do_message_loop_work()`, Brave adblock
//! CDP `Fetch` interception, and `OnPaint` pixel copies never block Slint's main thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use nitium_core::controls::TabId;
use welding::{
    CefRuntime, CefRuntimeConfig, CefSurfaceConfig, CefSurfaceEvent, CefSurfaceProducer,
    ContextMenuTarget, FrameTransfer, NativeFrame, NavigationEvent, PermissionKind,
    PlatformCefConfig, PlatformCefProducer, WebRequestId,
};

use crate::adblock::{AdBlocker, AdblockManager};
use crate::input::cursor_to_css;
use crate::ipc::{
    HostCommand, HostEvent, IpcContextAction, IpcEditAction, IpcImeAction,
    create_memfd_with_bytes, recv_msg, send_msg,
};
use crate::{resolve_cef_path, resolve_sandbox_mode};

const ACTIVE_TICK: Duration = Duration::from_millis(1);
const IDLE_TICK: Duration = Duration::from_millis(16);
const ACTIVE_WINDOW: Duration = Duration::from_millis(250);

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

/// Copies the current selection (supporting custom `copy` listeners, inputs, Shadow DOM, and
/// same-origin iframes) and returns the text to write into the host OS clipboard.
const CLIPBOARD_COPY_JS: &str = r#"(() => {
  let doc = document;
  let el = doc.activeElement;
  while (el) {
    if (el.shadowRoot && el.shadowRoot.activeElement) {
      el = el.shadowRoot.activeElement;
    } else if (el.tagName === 'IFRAME') {
      try {
        if (el.contentDocument && el.contentDocument.activeElement) {
          doc = el.contentDocument;
          el = doc.activeElement;
          continue;
        }
      } catch (_) {}
      break;
    } else {
      break;
    }
  }
  try {
    const dt = new DataTransfer();
    const ev = new ClipboardEvent('copy', { bubbles: true, cancelable: true, clipboardData: dt });
    (el || doc).dispatchEvent(ev);
    if (ev.defaultPrevented) {
      const custom = dt.getData('text/plain');
      if (custom) return custom;
    }
  } catch (_) {}
  let text = '';
  if (el && (el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && typeof el.selectionStart === 'number'))) {
    const start = el.selectionStart ?? 0;
    const end = el.selectionEnd ?? 0;
    if (end > start) text = el.value.slice(start, end);
  }
  if (!text) {
    const root = el && el.getRootNode ? el.getRootNode() : doc;
    const sel = (root && typeof root.getSelection === 'function' ? root.getSelection() : null) || doc.getSelection();
    if (sel) text = sel.toString();
  }
  return text || null;
})()"#;

/// Cuts the current selection from an editable element (supporting custom `cut` listeners,
/// inputs, contentEditable, Shadow DOM, and same-origin iframes) and returns the cut text.
const CLIPBOARD_CUT_JS: &str = r#"(() => {
  let doc = document;
  let el = doc.activeElement;
  while (el) {
    if (el.shadowRoot && el.shadowRoot.activeElement) {
      el = el.shadowRoot.activeElement;
    } else if (el.tagName === 'IFRAME') {
      try {
        if (el.contentDocument && el.contentDocument.activeElement) {
          doc = el.contentDocument;
          el = doc.activeElement;
          continue;
        }
      } catch (_) {}
      break;
    } else {
      break;
    }
  }
  try {
    const dt = new DataTransfer();
    const ev = new ClipboardEvent('cut', { bubbles: true, cancelable: true, clipboardData: dt });
    (el || doc).dispatchEvent(ev);
    if (ev.defaultPrevented) {
      const custom = dt.getData('text/plain');
      if (custom) return custom;
    }
  } catch (_) {}
  let text = '';
  const isInput = el && (el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && typeof el.selectionStart === 'number'));
  if (isInput) {
    const start = el.selectionStart ?? 0;
    const end = el.selectionEnd ?? 0;
    if (end > start) text = el.value.slice(start, end);
  } else {
    const root = el && el.getRootNode ? el.getRootNode() : doc;
    const sel = (root && typeof root.getSelection === 'function' ? root.getSelection() : null) || doc.getSelection();
    if (sel) text = sel.toString();
  }
  if (text) {
    const editable = (isInput && !el.readOnly && !el.disabled) || (el && el.isContentEditable);
    if (editable) {
      if (!doc.execCommand('delete') && isInput) {
        const start = el.selectionStart ?? 0;
        const end = el.selectionEnd ?? 0;
        el.setRangeText('', start, end, 'start');
        el.dispatchEvent(new Event('input', { bubbles: true }));
      }
    }
  }
  return text || null;
})()"#;

fn build_paste_js(text: &str) -> String {
    let encoded = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
  const text = {encoded};
  let doc = document;
  let el = doc.activeElement;
  while (el) {{
    if (el.shadowRoot && el.shadowRoot.activeElement) {{
      el = el.shadowRoot.activeElement;
    }} else if (el.tagName === 'IFRAME') {{
      try {{
        if (el.contentDocument && el.contentDocument.activeElement) {{
          doc = el.contentDocument;
          el = doc.activeElement;
          continue;
        }}
      }} catch (_) {{}}
      break;
    }} else {{
      break;
    }}
  }}
  try {{
    const dt = new DataTransfer();
    dt.setData('text/plain', text);
    const ev = new ClipboardEvent('paste', {{ bubbles: true, cancelable: true, clipboardData: dt }});
    (el || doc).dispatchEvent(ev);
    if (ev.defaultPrevented) return;
  }} catch (_) {{}}
  if (doc.execCommand('insertText', false, text)) return;
  if (el && (el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && typeof el.selectionStart === 'number')) && !el.readOnly && !el.disabled) {{
    const start = el.selectionStart ?? el.value.length;
    const end = el.selectionEnd ?? el.value.length;
    el.setRangeText(text, start, end, 'end');
    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
  }}
}})()"#
    )
}

struct HostTab {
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
}

struct CefHost {
    sock: RawFd,
    runtime: CefRuntime,
    request_filter: Option<welding::surface::RequestFilter>,
    cosmetic_blocker: Option<AdBlocker>,
    tabs: HashMap<TabId, HostTab>,
    closing_tabs: Vec<PlatformCefProducer>,
    active: Option<TabId>,
    next_page_tab_id: TabId,
    next_cdp_id: u64,
    next_internal_req_id: u64,
    viewport_size: PhysicalSize<u32>,
    scale_factor: f32,
    frame_rate: u32,
    dark_mode: bool,
    user_data_dir: Option<PathBuf>,
    download_dir: Option<PathBuf>,
    script_req_map: HashMap<WebRequestId, u64>,
    clipboard_req_ids: HashSet<WebRequestId>,
}

impl CefHost {
    fn emit(&self, event: &HostEvent) -> bool {
        send_msg(self.sock, event, None).is_ok()
    }

    fn emit_frame_shm(&self, width: u32, height: u32, bgra: &[u8]) -> bool {
        match create_memfd_with_bytes(bgra) {
            Ok(memfd) => send_msg(
                self.sock,
                &HostEvent::FrameShm {
                    width,
                    height,
                    byte_len: bgra.len(),
                },
                Some(memfd.as_raw_fd()),
            )
            .is_ok(),
            Err(err) => {
                eprintln!("nitium-cef-host: memfd creation failed: {err}");
                true
            }
        }
    }

    fn emit_frame_dmabuf(&self, dmabuf: welding::native_frame::DmaBufImage) -> bool {
        let size = dmabuf.size();
        let drm_format = dmabuf.drm_format();
        let modifier = dmabuf.modifier();
        let is_rgba = matches!(
            dmabuf.format(),
            welding::wgpu::TextureFormat::Rgba8Unorm | welding::wgpu::TextureFormat::Rgba8UnormSrgb
        );
        let (buffers, planes) = dmabuf.into_owned_parts();
        let (Some(fd), Some(plane)) = (buffers.first(), planes.first()) else {
            return true;
        };
        send_msg(
            self.sock,
            &HostEvent::FrameDmaBuf {
                width: size.width,
                height: size.height,
                drm_format,
                modifier,
                stride: plane.stride(),
                offset: plane.offset(),
                byte_len: plane.size(),
                is_rgba,
            },
            Some(fd.as_raw_fd()),
        )
        .is_ok()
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

    fn create_tab(&mut self, tab_id: TabId, url: &str, visible: bool) -> Result<(), String> {
        let initial_size = self.viewport_size;
        let initial_scale = self.scale_factor;
        let transfer = match std::env::var("NITIUM_CEF_TRANSFER").ok().as_deref() {
            Some("cpu") => FrameTransfer::CpuOnly,
            Some("gpu") => FrameTransfer::GpuOnly,
            _ => FrameTransfer::PreferGpu,
        };
        let surface = CefSurfaceConfig {
            initial_url: url.to_string(),
            initial_size,
            scale_factor: initial_scale,
            frame_rate: self.frame_rate,
            prefer_accelerated: transfer != FrameTransfer::CpuOnly,
            user_data_dir: self.user_data_dir.clone(),
            devtools_protocol: true,
            handle_permission_requests: true,
            handle_auth_challenges: true,
            download_dir: self.download_dir.clone(),
            request_filter: self.request_filter.clone(),
            ..CefSurfaceConfig::default()
        };
        let options = welding::linux_cef::LinuxFrameOptions {
            transfer,
            render_node: None,
        };
        let mut producer = welding::linux_cef::LinuxCefProducer::new_with_frame_options(
            &self.runtime,
            PlatformCefConfig { surface },
            options,
        )
        .map_err(|err| format!("failed to create tab {tab_id}: {err}"))?;
        let _ = producer.set_visible(visible);

        self.tabs.insert(
            tab_id,
            HostTab {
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
            },
        );
        self.apply_theme_to_tab(tab_id);
        Ok(())
    }

    fn open_page_tab(&mut self, url: &str) {
        let tab_id = self.next_page_tab_id;
        self.next_page_tab_id += 1;
        match self.create_tab(tab_id, url, false) {
            Ok(()) => {
                let _ = self.emit(&HostEvent::TabOpened {
                    tab: tab_id,
                    url: url.to_string(),
                });
            }
            Err(err) => eprintln!("nitium-cef-host: {err}"),
        }
    }

    fn active_tab_mut(&mut self) -> Option<&mut HostTab> {
        let id = self.active?;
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
        let Ok(css_json) = serde_json::to_string(&css) else {
            return;
        };
        let script = format!(
            r#"(() => {{
  const id = '__nitium_cosmetic';
  let style = document.getElementById(id);
  if (!style) {{
    style = document.createElement('style');
    style.id = id;
    const target = document.head || document.documentElement;
    if (!target) return;
    target.appendChild(style);
  }}
  style.textContent = {css_json};
}})()"#
        );
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            let _ = tab
                .producer
                .execute_script(&script, "nitium://adblock-cosmetic");
        }
    }

    fn sync_active_frame_rate(&mut self, target: u32) {
        if let Some(tab) = self.active_tab_mut() {
            if tab.applied_frame_rate != target {
                let _ = tab.producer.set_frame_rate(target);
                tab.applied_frame_rate = target;
            }
        }
    }

    fn hide_active_tab(&mut self) {
        let base = self.frame_rate;
        if let Some(prev) = self.active_tab_mut() {
            if prev.applied_frame_rate != base {
                let _ = prev.producer.set_frame_rate(base);
                prev.applied_frame_rate = base;
            }
            let _ = prev.producer.set_visible(false);
        }
    }

    fn handle_command(&mut self, cmd: HostCommand) -> bool {
        match cmd {
            HostCommand::Init { .. } => {}
            HostCommand::OpenTab { tab, url, activate } => {
                let should_activate = activate || self.active.is_none();
                if let Err(err) = self.create_tab(tab, &url, should_activate) {
                    eprintln!("nitium-cef-host: {err}");
                    return true;
                }
                if should_activate {
                    self.hide_active_tab();
                    self.active = Some(tab);
                }
            }
            HostCommand::CloseTab { tab } => {
                if let Some(mut removed) = self.tabs.remove(&tab) {
                    let _ = removed.producer.close();
                    self.closing_tabs.push(removed.producer);
                }
                if self.active == Some(tab) {
                    self.active = None;
                }
            }
            HostCommand::ActivateTab { tab } => {
                if self.active == Some(tab) || !self.tabs.contains_key(&tab) {
                    return true;
                }
                self.hide_active_tab();
                self.active = Some(tab);
                let size = self.viewport_size;
                let scale = self.scale_factor;
                if let Some(next) = self.tabs.get_mut(&tab) {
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
                    let zoom = 1.2_f64.powf(next.producer.zoom_level()) as f32;
                    let _ = self.emit(&HostEvent::Zoom { zoom });
                }
            }
            HostCommand::LoadUrl { url } => {
                if let Some(tab) = self.active_tab_mut() {
                    let _ = tab.producer.navigate_to_url(&url);
                }
            }
            HostCommand::GoBack => {
                if let Some(tab) = self.active_tab_mut() {
                    let _ = tab.producer.go_back();
                }
            }
            HostCommand::GoForward => {
                if let Some(tab) = self.active_tab_mut() {
                    let _ = tab.producer.go_forward();
                }
            }
            HostCommand::Reload => {
                if let Some(tab) = self.active_tab_mut() {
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
                width,
                height,
                scale_factor,
            } => {
                let size = PhysicalSize::new(width.max(1), height.max(1));
                self.viewport_size = size;
                self.scale_factor = scale_factor;
                if let Some(active_id) = self.active
                    && let Some(tab) = self.tabs.get_mut(&active_id)
                {
                    if (tab.applied_scale - scale_factor).abs() > f32::EPSILON {
                        tab.applied_scale = scale_factor;
                        tab.applied_size = size;
                        let _ = tab.producer.set_scale_factor(scale_factor);
                        let _ = tab.producer.resize(size);
                    } else if tab.applied_size != size {
                        tab.applied_size = size;
                        let _ = tab.producer.resize(size);
                    }
                }
            }
            HostCommand::Mouse(ev) => {
                let is_release = matches!(ev.action, crate::ipc::IpcMouseAction::Released);
                if let Some(tab) = self.active_tab_mut() {
                    let _ = tab.producer.send_mouse_input(ev.into());
                    if is_release {
                        tab.ime_probe_delay = 4;
                    }
                }
            }
            HostCommand::Key(ev) => {
                let may_move_focus = matches!(ev.kind, crate::ipc::IpcKeyKind::RawKeyDown)
                    && matches!(ev.windows_key_code, 0x09 | 0x0D | 0x1B);
                if let Some(tab) = self.active_tab_mut() {
                    let _ = tab.producer.send_keyboard_input(ev.into());
                    if may_move_focus {
                        tab.ime_probe_delay = 4;
                    }
                }
            }
            HostCommand::Ime(action) => {
                if let Some(tab) = self.active_tab_mut() {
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
            HostCommand::ClipboardCopy => {
                if let Some(tab_id) = self.active {
                    self.request_clipboard_script(tab_id, CLIPBOARD_COPY_JS);
                }
            }
            HostCommand::ClipboardCut => {
                if let Some(tab_id) = self.active {
                    self.request_clipboard_script(tab_id, CLIPBOARD_CUT_JS);
                }
            }
            HostCommand::ClipboardPaste { text } => {
                if let Some(tab_id) = self.active {
                    self.paste_into_tab(tab_id, &text);
                }
            }
            HostCommand::EditAction(action) => {
                if let Some(tab) = self.active_tab_mut() {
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
            HostCommand::SetZoom { zoom } => {
                let level = f64::from(zoom.max(0.1)).ln() / 1.2_f64.ln();
                if let Some(tab) = self.active_tab_mut() {
                    let _ = tab.producer.set_zoom_level(level);
                }
                let _ = self.emit(&HostEvent::Zoom { zoom });
            }
            HostCommand::EvaluateScript { id, script } => {
                let req_id = WebRequestId::new(self.next_internal_req_id);
                self.next_internal_req_id += 1;
                let accepted = self
                    .active_tab_mut()
                    .is_some_and(|tab| tab.producer.request_script_result(req_id, &script).is_ok());
                if accepted {
                    self.script_req_map.insert(req_id, id);
                } else {
                    let _ = self.emit(&HostEvent::ScriptResult { id, result: None });
                }
            }
            HostCommand::ClearBrowsingData => {
                // All tabs share one persistent RequestContext, so clearing via the active
                // (or first available) tab clears the shared cookie jar, storage, and cache.
                let target_id = self.active.or_else(|| self.tabs.keys().next().copied());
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
                IpcContextAction::OpenLinkInNewTab(url) => self.open_page_tab(&url),
                IpcContextAction::CopyLink(url) => {
                    let _ = self.emit(&HostEvent::ClipboardWrite { text: url });
                }
                IpcContextAction::CopySelection => {
                    self.request_clipboard_script(tab, CLIPBOARD_COPY_JS);
                }
                IpcContextAction::CutSelection => {
                    self.request_clipboard_script(tab, CLIPBOARD_CUT_JS);
                }
                IpcContextAction::PasteClipboard => {
                    // Handled on the parent side (which reads the OS clipboard and sends
                    // `HostCommand::ClipboardPaste`).
                }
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
            HostCommand::Shutdown => return false,
        }
        true
    }

    fn tick(&mut self) -> (bool, Option<(u32, u32)>) {
        self.runtime.do_message_loop_work();
        self.closing_tabs.retain(|p| !p.is_closed());

        let mut new_window_urls = Vec::new();
        let mut cosmetic_injections: Vec<(TabId, String)> = Vec::new();
        let mut emitted_frame: Option<(u32, u32)> = None;
        let tab_ids: Vec<TabId> = self.tabs.keys().copied().collect();

        for tab_id in tab_ids {
            let Some(tab) = self.tabs.get_mut(&tab_id) else {
                continue;
            };

            // Drain any CDP command responses so welding's bounded queue never fills.
            while tab.producer.poll_devtools_message().is_some() {}

            let mut tab_events = Vec::new();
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
                            if Some(tab_id) == self.active {
                                tab.ime_probe_delay = 3;
                            }
                        }
                        NavigationEvent::LoadError { .. } => {
                            tab_events.push(HostEvent::Loading {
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
                            tab_events.push(HostEvent::ContextMenu {
                                tab: tab_id,
                                editable: targets.contains(&ContextMenuTarget::Editable),
                                link_url,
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
                            let origin = if port == 0 {
                                host
                            } else {
                                format!("{host}:{port}")
                            };
                            let message = match (is_proxy, realm.is_empty()) {
                                (true, true) => "Proxy requires authentication.".to_string(),
                                (true, false) => {
                                    format!("Proxy requires authentication ({realm}).")
                                }
                                (false, true) => "Sign in to access this site.".to_string(),
                                (false, false) => format!("Sign in ({realm})."),
                            };
                            tab_events.push(HostEvent::AuthChallenged {
                                tab: tab_id,
                                id,
                                origin,
                                message,
                            });
                        }
                        NavigationEvent::DownloadStarted {
                            suggested_filename,
                            destination_path,
                            ..
                        } => {
                            eprintln!(
                                "nitium-cef-host: download started: {suggested_filename} -> {}",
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
                                    "nitium-cef-host: download failed ({}): {err}",
                                    destination_path.display()
                                );
                            } else {
                                eprintln!(
                                    "nitium-cef-host: download finished: {}",
                                    destination_path.display()
                                );
                            }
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
                        eprintln!("nitium-cef-host: tab {tab_id} producer failed: {message}");
                    }
                    _ => {}
                }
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

            if Some(tab_id) == self.active {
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
                                "nitium-cef-host: tab {tab_id} first frame ({}x{}, {:?}, {:?})",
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
                        eprintln!("nitium-cef-host: acquire frame error: {err}");
                    }
                }
            }

            for ev in &tab_events {
                if !self.emit(ev) {
                    return (false, emitted_frame);
                }
            }
            if let Some(frame) = frame_to_send {
                let sz = frame.size();
                let ok = match frame {
                    NativeFrame::DmaBufImage(dmabuf) => self.emit_frame_dmabuf(dmabuf),
                    NativeFrame::CpuBitmap(bmp) => {
                        self.emit_frame_shm(bmp.size.width, bmp.size.height, &bmp.data)
                    }
                    _ => true,
                };
                if !ok {
                    return (false, emitted_frame);
                }
                emitted_frame = Some((sz.width, sz.height));
            }
        }

        for (tab_id, url) in cosmetic_injections {
            self.inject_cosmetic_css(tab_id, &url);
        }
        for url in new_window_urls {
            self.open_page_tab(&url);
        }
        (true, emitted_frame)
    }

    fn shutdown(&mut self) {
        let target_id = self.active.or_else(|| self.tabs.keys().next().copied());
        if let Some(tab) = target_id.and_then(|id| self.tabs.get_mut(&id)) {
            let _ = tab.producer.flush_cookies();
        }
        let tabs: Vec<HostTab> = self.tabs.drain().map(|(_, t)| t).collect();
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

/// Chromium switches that trim unused browser-chrome background services and
/// cap disk cache growth for embedded CEF usage.
fn default_cef_switches() -> Vec<(String, Option<String>)> {
    vec![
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
    ]
}

/// Entry point for the `--cef-host <fd>` child process. Never returns normally; returns an
/// exit code to pass to `std::process::exit`.
pub(crate) fn run_cef_host(sock_fd: RawFd) -> i32 {
    // Ensure we exit automatically if the parent Slint UI process dies unexpectedly.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
    }

    // Receive the initial Init command from the UI process.
    let init = match recv_msg::<HostCommand>(sock_fd) {
        Ok((HostCommand::Init {
            width,
            height,
            scale_factor,
            frame_rate,
            dark_mode,
            profile_dir,
        }, _)) => (width, height, scale_factor, frame_rate, dark_mode, profile_dir),
        Ok(_) => {
            let _ = send_msg(
                sock_fd,
                &HostEvent::InitFailed {
                    message: "expected HostCommand::Init as first message".into(),
                },
                None,
            );
            return 1;
        }
        Err(err) => {
            eprintln!("nitium-cef-host: failed to read Init: {err}");
            return 1;
        }
    };

    let (width, height, scale_factor, frame_rate, dark_mode, init_profile_dir) = init;

    let cef_path = match resolve_cef_path() {
        Ok(p) => p,
        Err(message) => {
            let _ = send_msg(sock_fd, &HostEvent::InitFailed { message }, None);
            return 1;
        }
    };
    let sandbox = resolve_sandbox_mode();

    let mut rt_config = CefRuntimeConfig::new(&cef_path, sandbox);
    rt_config.command_line_switches = default_cef_switches();
    let cef_root = std::env::var_os("NITIUM_CEF_PROFILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| init_profile_dir.map(|d| d.join("cef")))
        .or_else(|| {
            nitium_core::profile::Profile::default_location().map(|p| p.engine_dir().join("cef"))
        })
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

    let runtime = match CefRuntime::initialize(rt_config) {
        Ok(rt) => rt,
        Err(err) => {
            let _ = send_msg(
                sock_fd,
                &HostEvent::InitFailed {
                    message: format!("CEF initialization failed: {err}"),
                },
                None,
            );
            return 1;
        }
    };

    let download_dir = dirs::download_dir().or_else(|| {
        std::env::current_dir()
            .ok()
            .map(|cwd| cwd.join(".cache").join("downloads"))
    });
    if let Some(dir) = download_dir.as_ref() {
        let _ = std::fs::create_dir_all(dir);
    }

    if send_msg(sock_fd, &HostEvent::Ready, None).is_err() {
        return 0;
    }

    // Spawn a dedicated reader thread so CEF's pump loop never blocks on socket I/O.
    let (cmd_tx, cmd_rx) = mpsc::channel::<HostCommand>();
    std::thread::spawn(move || {
        loop {
            match recv_msg::<HostCommand>(sock_fd) {
                Ok((cmd, _)) => {
                    let is_shutdown = matches!(cmd, HostCommand::Shutdown);
                    if cmd_tx.send(cmd).is_err() || is_shutdown {
                        break;
                    }
                }
                Err(_) => {
                    let _ = cmd_tx.send(HostCommand::Shutdown);
                    break;
                }
            }
        }
    });

    let adblock_enabled = !std::env::var("NITIUM_ADBLOCK")
        .map(|v| v == "0" || v.eq_ignore_ascii_case("false"))
        .unwrap_or(false);
    let (request_filter, cosmetic_blocker): (
        Option<welding::surface::RequestFilter>,
        Option<AdBlocker>,
    ) = if adblock_enabled {
        let adblock_dir = std::env::var_os("NITIUM_PROFILE_DIR")
            .filter(|v| !v.is_empty())
            .map(|d| PathBuf::from(d).join("adblock"))
            .or_else(|| {
                nitium_core::profile::Profile::default_location().map(|p| p.adblock_dir())
            });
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
    } else {
        (None, None)
    };

    let mut host = CefHost {
        sock: sock_fd,
        runtime,
        request_filter,
        cosmetic_blocker,
        tabs: HashMap::new(),
        closing_tabs: Vec::new(),
        active: None,
        // Use a high range for page-initiated tabs (`window.open`) so IDs never collide
        // with UI-allocated TabIds (`1, 2, 3, ...`).
        next_page_tab_id: 500_000,
        next_cdp_id: 1,
        next_internal_req_id: 1,
        viewport_size: PhysicalSize::new(width.max(1), height.max(1)),
        scale_factor,
        frame_rate: frame_rate.clamp(30, 240),
        dark_mode,
        user_data_dir,
        download_dir,
        script_req_map: HashMap::new(),
        clipboard_req_ids: HashSet::new(),
    };

    let mut last_activity = Instant::now();
    let mut last_resize_at = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut queued_cmd: Option<HostCommand> = None;
    let fps_diag = std::env::var_os("NITIUM_CEF_FPS").is_some();
    let mut diag_start = Instant::now();
    let mut diag_resizes: u32 = 0;
    let mut diag_frames: u32 = 0;
    let mut diag_ticks: u32 = 0;
    let mut diag_tick_sum_ms: f64 = 0.0;
    let mut diag_tick_max_ms: f64 = 0.0;

    'main: loop {
        // Drain pending commands, coalescing consecutive Resize commands to the latest one.
        let mut pending_resize: Option<(u32, u32, f32)> = None;
        let mut got_command = false;
        let mut got_resize = false;
        let mut next_cmd = queued_cmd.take().or_else(|| cmd_rx.try_recv().ok());
        while let Some(cmd) = next_cmd {
            got_command = true;
            if let HostCommand::Resize {
                width,
                height,
                scale_factor,
            } = cmd
            {
                pending_resize = Some((width, height, scale_factor));
                next_cmd = cmd_rx.try_recv().ok();
                continue;
            }
            if let Some((w, h, s)) = pending_resize.take() {
                diag_resizes += 1;
                got_resize = true;
                host.handle_command(HostCommand::Resize {
                    width: w,
                    height: h,
                    scale_factor: s,
                });
            }
            if !host.handle_command(cmd) {
                break 'main;
            }
            next_cmd = cmd_rx.try_recv().ok();
        }
        if let Some((w, h, s)) = pending_resize.take() {
            diag_resizes += 1;
            got_resize = true;
            host.handle_command(HostCommand::Resize {
                width: w,
                height: h,
                scale_factor: s,
            });
        }

        // During active window resizing, Chromium's FrameSinkVideoCapturer enforces
        // `min_capture_period = 1 / windowless_frame_rate`, which beats against the
        // compositor's resize cadence and drops ~1/3 of frames (60Hz -> 40fps).
        // Temporarily double the capturer ceiling while resizing (and settle back to
        // the display's native refresh rate after `ACTIVE_WINDOW`) so steady-state
        // rendering stays strictly at the monitor's refresh rate.
        let now = Instant::now();
        if got_resize {
            last_resize_at = now;
        }
        let target_rate = if now.duration_since(last_resize_at) < ACTIVE_WINDOW {
            (host.frame_rate.saturating_mul(2)).clamp(60, 240)
        } else {
            host.frame_rate
        };
        host.sync_active_frame_rate(target_rate);

        let tick_t0 = if fps_diag { Some(Instant::now()) } else { None };
        let (alive, emitted_frame) = host.tick();
        if let Some(t0) = tick_t0 {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            diag_ticks += 1;
            diag_tick_sum_ms += ms;
            if ms > diag_tick_max_ms {
                diag_tick_max_ms = ms;
            }
            if emitted_frame.is_some() {
                diag_frames += 1;
            }
            let elapsed = diag_start.elapsed();
            if elapsed >= Duration::from_secs(1) && (diag_frames > 0 || diag_resizes > 0) {
                let secs = elapsed.as_secs_f64();
                eprintln!(
                    "[cef-host-fps] emitted={:.1} fps ({} frames, {} resizes, tick_avg={:.2}ms, tick_max={:.2}ms)",
                    f64::from(diag_frames) / secs,
                    diag_frames,
                    diag_resizes,
                    if diag_ticks > 0 { diag_tick_sum_ms / f64::from(diag_ticks) } else { 0.0 },
                    diag_tick_max_ms
                );
                diag_start = Instant::now();
                diag_resizes = 0;
                diag_frames = 0;
                diag_ticks = 0;
                diag_tick_sum_ms = 0.0;
                diag_tick_max_ms = 0.0;
            }
        }
        if !alive {
            break 'main;
        }
        if got_command || emitted_frame.is_some() {
            last_activity = Instant::now();
        }

        // Wake immediately on incoming UI commands; otherwise pump CEF at high cadence
        // while active (input/frames) and relax when idle.
        let wait = if last_activity.elapsed() < ACTIVE_WINDOW {
            ACTIVE_TICK
        } else {
            IDLE_TICK
        };
        match cmd_rx.recv_timeout(wait) {
            Ok(cmd) => queued_cmd = Some(cmd),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break 'main,
        }
    }

    host.shutdown();
    0
}

fn format_permission_message(permissions: &[PermissionKind]) -> String {
    let names: Vec<&str> = permissions
        .iter()
        .map(|kind| match kind {
            PermissionKind::CameraStream => "camera",
            PermissionKind::MicStream => "microphone",
            PermissionKind::Geolocation => "location",
            PermissionKind::Notifications => "notifications",
            PermissionKind::Clipboard => "clipboard",
            PermissionKind::MidiSysex => "MIDI devices",
            PermissionKind::PointerLock => "pointer lock",
            PermissionKind::KeyboardLock => "keyboard lock",
            PermissionKind::LocalFonts => "local fonts",
            PermissionKind::StorageAccess => "storage access",
            PermissionKind::DesktopAudioCapture => "system audio capture",
            PermissionKind::DesktopVideoCapture => "screen capture",
            _ => "a browser feature",
        })
        .collect();
    let what = if names.is_empty() {
        "a browser feature".to_string()
    } else {
        names.join(", ")
    };
    format!("Allow this site to access {what}?")
}

fn parse_ime_probe_rect(json: &str, scale_factor: f32) -> Option<[f32; 4]> {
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
    Some([
        x * scale_factor,
        y * scale_factor,
        (w * scale_factor).max(1.0),
        (h * scale_factor).max(1.0),
    ])
}
