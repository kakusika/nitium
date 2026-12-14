//! JavaScript snippets and dialog/IME formatting helpers shared across CEF backends.

use welding::PermissionKind;

/// Traverses open Shadow DOM roots and same-origin iframes to find `(doc, el)` for the focused
/// element.
const RESOLVE_ACTIVE_ELEMENT_JS: &str = r#"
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
"#;

/// Probes whether the focused DOM element (traversing open Shadow DOM roots) is an editable
/// text field, returning `[x, y, width, height]` in CSS pixels or `null`.
pub(crate) const IME_FOCUS_PROBE_JS: &str = r#"(() => {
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

/// Builds a JS snippet that copies the current selection (supporting custom `copy` listeners,
/// inputs, Shadow DOM, and same-origin iframes) and returns the selected text.
pub(crate) fn clipboard_copy_js() -> String {
    format!(
        r#"(() => {{{RESOLVE_ACTIVE_ELEMENT_JS}
  try {{
    const dt = new DataTransfer();
    const ev = new ClipboardEvent('copy', {{ bubbles: true, cancelable: true, clipboardData: dt }});
    (el || doc).dispatchEvent(ev);
    if (ev.defaultPrevented) {{
      const custom = dt.getData('text/plain');
      if (custom) return custom;
    }}
  }} catch (_) {{}}
  let text = '';
  if (el && (el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && typeof el.selectionStart === 'number'))) {{
    const start = el.selectionStart ?? 0;
    const end = el.selectionEnd ?? 0;
    if (end > start) text = el.value.slice(start, end);
  }}
  if (!text) {{
    const root = el && el.getRootNode ? el.getRootNode() : doc;
    const sel = (root && typeof root.getSelection === 'function' ? root.getSelection() : null) || doc.getSelection();
    if (sel) text = sel.toString();
  }}
  return text || null;
}})()"#
    )
}

/// Builds a JS snippet that cuts the current selection from an editable element and returns it.
pub(crate) fn clipboard_cut_js() -> String {
    format!(
        r#"(() => {{{RESOLVE_ACTIVE_ELEMENT_JS}
  try {{
    const dt = new DataTransfer();
    const ev = new ClipboardEvent('cut', {{ bubbles: true, cancelable: true, clipboardData: dt }});
    (el || doc).dispatchEvent(ev);
    if (ev.defaultPrevented) {{
      const custom = dt.getData('text/plain');
      if (custom) return custom;
    }}
  }} catch (_) {{}}
  let text = '';
  const isInput = el && (el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && typeof el.selectionStart === 'number'));
  if (isInput) {{
    const start = el.selectionStart ?? 0;
    const end = el.selectionEnd ?? 0;
    if (end > start) text = el.value.slice(start, end);
  }} else {{
    const root = el && el.getRootNode ? el.getRootNode() : doc;
    const sel = (root && typeof root.getSelection === 'function' ? root.getSelection() : null) || doc.getSelection();
    if (sel) text = sel.toString();
  }}
  if (text) {{
    const editable = (isInput && !el.readOnly && !el.disabled) || (el && el.isContentEditable);
    if (editable) {{
      if (!doc.execCommand('delete') && isInput) {{
        const start = el.selectionStart ?? 0;
        const end = el.selectionEnd ?? 0;
        el.setRangeText('', start, end, 'start');
        el.dispatchEvent(new Event('input', {{ bubbles: true }}));
      }}
    }}
  }}
  return text || null;
}})()"#
    )
}

/// Builds a JS snippet that pastes `text` into the focused editable element.
pub(crate) fn build_paste_js(text: &str) -> String {
    let encoded = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
  const text = {encoded};{RESOLVE_ACTIVE_ELEMENT_JS}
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

/// Builds a JS snippet that injects or updates the adblock cosmetic stylesheet.
pub(crate) fn build_cosmetic_css_js(css: &str) -> Option<String> {
    let css_json = serde_json::to_string(css).ok()?;
    Some(format!(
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
    ))
}

/// Parses the JSON `[x, y, width, height]` array returned by [`IME_FOCUS_PROBE_JS`] into
/// physical pixels scaled by `scale_factor`.
pub(crate) fn parse_ime_probe_rect(json: &str, scale_factor: f32) -> Option<[f32; 4]> {
    let trimmed = json.trim();
    if trimmed == "null" || trimmed.is_empty() {
        return None;
    }
    let vals: Vec<f32> = serde_json::from_str(trimmed).ok()?;
    if vals.len() != 4 {
        return None;
    }
    let s = scale_factor.max(0.5);
    Some([
        vals[0] * s,
        vals[1] * s,
        (vals[2] * s).max(1.0),
        (vals[3] * s).max(1.0),
    ])
}

pub(crate) fn format_permission_message(permissions: &[PermissionKind]) -> String {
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

pub(crate) fn format_auth_dialog(
    host: String,
    port: u16,
    realm: &str,
    is_proxy: bool,
) -> (String, String) {
    let origin = if port == 0 {
        host
    } else {
        format!("{host}:{port}")
    };
    let message = match (is_proxy, realm.is_empty()) {
        (true, true) => "Proxy requires authentication.".to_string(),
        (true, false) => format!("Proxy requires authentication ({realm})."),
        (false, true) => "Sign in to access this site.".to_string(),
        (false, false) => format!("Sign in ({realm})."),
    };
    (origin, message)
}
