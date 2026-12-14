//! Generates engine-agnostic JavaScript for filling login forms on web pages.
//!
//! Uses `HTMLInputElement.prototype.value`'s native setter and dispatches `input`
//! and `change` events so React, Vue, Svelte, and Angular forms pick up the filled values.

/// Builds a self-contained JS snippet that fills `username` and `password` into
/// the active page's login form (traversing open Shadow DOM roots).
pub fn build_autofill_script(username: &str, password: &str) -> String {
    let user_json = serde_json::to_string(username).unwrap_or_else(|_| "\"\"".into());
    let pass_json = serde_json::to_string(password).unwrap_or_else(|_| "\"\"".into());

    format!(
        r#"(() => {{
  const username = {user_json};
  const password = {pass_json};

  function collectInputs(root, out) {{
    if (!root) return;
    const nodes = root.querySelectorAll('input');
    for (const el of nodes) {{
      out.push(el);
    }}
    const all = root.querySelectorAll('*');
    for (const el of all) {{
      if (el.shadowRoot) collectInputs(el.shadowRoot, out);
    }}
  }}

  function isVisible(el) {{
    if (!el || el.disabled || el.readOnly) return false;
    const style = window.getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden') return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  }}

  function setNativeValue(el, value) {{
    if (!el || !value) return false;
    const proto = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value');
    if (proto && proto.set) {{
      proto.set.call(el, value);
    }} else {{
      el.value = value;
    }}
    el.dispatchEvent(new Event('input', {{ bubbles: true, composed: true }}));
    el.dispatchEvent(new Event('change', {{ bubbles: true, composed: true }}));
    return true;
  }}

  const allInputs = [];
  collectInputs(document, allInputs);
  const visible = allInputs.filter(isVisible);

  const passInput = visible.find(el => (el.type || '').toLowerCase() === 'password');
  const isUserCandidate = (el) => {{
    const t = (el.type || 'text').toLowerCase();
    if (!['text', 'email', 'tel', ''].includes(t)) return false;
    const hint = ((el.autocomplete || '') + ' ' + (el.name || '') + ' ' + (el.id || '') + ' ' + (el.placeholder || '')).toLowerCase();
    return t === 'email' || /user|mail|login|account|id/.test(hint);
  }};

  let userInput = null;
  if (passInput) {{
    const idx = visible.indexOf(passInput);
    for (let i = idx - 1; i >= 0; i--) {{
      const t = (visible[i].type || 'text').toLowerCase();
      if (['text', 'email', 'tel', ''].includes(t)) {{
        userInput = visible[i];
        break;
      }}
    }}
  }}
  if (!userInput) {{
    userInput = visible.find(isUserCandidate) || null;
  }}

  let filled = false;
  if (userInput && username) {{
    userInput.focus();
    filled = setNativeValue(userInput, username) || filled;
  }}
  if (passInput && password) {{
    passInput.focus();
    filled = setNativeValue(passInput, password) || filled;
  }}
  return filled;
}})()"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_hostile_credentials_safely() {
        let js = build_autofill_script("a\"b'\\c\n", "p</script>;\"'\\");
        assert!(js.contains(r#""a\"b'\\c\n""#));
        assert!(js.contains("HTMLInputElement.prototype"));
    }
}
