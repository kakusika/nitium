//! Translation between Slint input events and `welding` CEF input events.

use slint::language::{
    KeyEvent as SlintKeyEvent, KeyboardModifiers, PointerEvent, PointerEventButton,
    PointerEventKind, PointerScrollEvent,
};
use slint::platform::Key as SlintKey;
use slint::SharedString;
use welding::{
    CursorShape, EventModifiers, KeyEvent as CefKeyEvent, KeyEventKind, MouseAction, MouseButton,
    MouseEvent,
};

#[derive(Default, Clone, Copy)]
pub(crate) struct MouseButtonState {
    pub left: bool,
    pub middle: bool,
    pub right: bool,
}

impl MouseButtonState {
    pub fn apply(&mut self, button: MouseButton, pressed: bool) {
        match button {
            MouseButton::Left => self.left = pressed,
            MouseButton::Middle => self.middle = pressed,
            MouseButton::Right => self.right = pressed,
        }
    }

    pub fn modifiers(&self, kb: Option<&KeyboardModifiers>) -> EventModifiers {
        EventModifiers {
            shift: kb.is_some_and(|m| m.shift),
            ctrl: kb.is_some_and(|m| m.control),
            alt: kb.is_some_and(|m| m.alt),
            meta: kb.is_some_and(|m| m.meta),
            left_mouse_button: self.left,
            middle_mouse_button: self.middle,
            right_mouse_button: self.right,
        }
    }
}

pub(crate) fn pointer_to_cef(
    event: &PointerEvent,
    x: f32,
    y: f32,
    buttons: &mut MouseButtonState,
) -> Option<MouseEvent> {
    let button = match event.button {
        PointerEventButton::Left => MouseButton::Left,
        PointerEventButton::Right => MouseButton::Right,
        PointerEventButton::Middle => MouseButton::Middle,
        _ => MouseButton::Left,
    };

    let action = match event.kind {
        PointerEventKind::Down => {
            buttons.apply(button, true);
            MouseAction::Pressed
        }
        PointerEventKind::Up => {
            buttons.apply(button, false);
            MouseAction::Released
        }
        PointerEventKind::Move => MouseAction::Moved,
        PointerEventKind::Cancel => {
            buttons.apply(button, false);
            return None;
        }
        _ => return None,
    };

    Some(MouseEvent {
        x: x.round() as i32,
        y: y.round() as i32,
        button,
        action,
        modifiers: buttons.modifiers(None),
    })
}

pub(crate) fn scroll_to_cef(
    event: &PointerScrollEvent,
    x: f32,
    y: f32,
    scale_factor: f32,
    buttons: &MouseButtonState,
) -> MouseEvent {
    MouseEvent {
        x: x.round() as i32,
        y: y.round() as i32,
        button: MouseButton::Left,
        action: MouseAction::WheelScrolled {
            delta_x: (event.delta_x * scale_factor).round() as i32,
            delta_y: (event.delta_y * scale_factor).round() as i32,
        },
        modifiers: buttons.modifiers(Some(&event.modifiers)),
    }
}

/// Converts a Slint key event into one or two CEF key events (`RawKeyDown` + optional `Char`,
/// or `KeyUp`).
pub(crate) fn key_to_cef(
    event: &SlintKeyEvent,
    is_pressed: bool,
    buttons: &MouseButtonState,
) -> Vec<CefKeyEvent> {
    let modifiers = buttons.modifiers(Some(&event.modifiers));
    let text = event.text.as_str();
    let (vk, ch) = map_slint_key(text, &modifiers);

    if !is_pressed {
        return vec![CefKeyEvent {
            kind: KeyEventKind::KeyUp,
            windows_key_code: vk,
            native_key_code: 0,
            character: ch,
            modifiers,
        }];
    }

    let mut out = vec![CefKeyEvent {
        kind: KeyEventKind::RawKeyDown,
        windows_key_code: vk,
        native_key_code: 0,
        character: ch,
        modifiers,
    }];

    // Emit a Char event for printable text (and Enter) when no command modifier is held.
    if !modifiers.ctrl && !modifiers.alt && !modifiers.meta {
        if let Some(c) = ch {
            if !c.is_control() || c == '\r' {
                out.push(CefKeyEvent {
                    kind: KeyEventKind::Char,
                    windows_key_code: c as i32,
                    native_key_code: 0,
                    character: Some(c),
                    modifiers,
                });
            }
        }
    }

    out
}

fn map_slint_key(text: &str, modifiers: &EventModifiers) -> (i32, Option<char>) {
    macro_rules! check {
        ($k:expr, $vk:expr, $ch:expr) => {
            if text == SharedString::from($k).as_str() {
                return ($vk, $ch);
            }
        };
    }

    check!(SlintKey::Backspace, 0x08, None);
    check!(SlintKey::Tab, 0x09, None);
    check!(SlintKey::Return, 0x0D, Some('\r'));
    check!(SlintKey::Escape, 0x1B, None);
    check!(SlintKey::Delete, 0x2E, None);

    check!(SlintKey::Shift, 0x10, None);
    check!(SlintKey::ShiftR, 0x10, None);
    check!(SlintKey::Control, 0x11, None);
    check!(SlintKey::ControlR, 0x11, None);
    check!(SlintKey::Alt, 0x12, None);
    check!(SlintKey::AltGr, 0x12, None);
    check!(SlintKey::Meta, 0x5B, None);
    check!(SlintKey::MetaR, 0x5C, None);

    check!(SlintKey::PageUp, 0x21, None);
    check!(SlintKey::PageDown, 0x22, None);
    check!(SlintKey::End, 0x23, None);
    check!(SlintKey::Home, 0x24, None);
    check!(SlintKey::LeftArrow, 0x25, None);
    check!(SlintKey::UpArrow, 0x26, None);
    check!(SlintKey::RightArrow, 0x27, None);
    check!(SlintKey::DownArrow, 0x28, None);
    check!(SlintKey::Insert, 0x2D, None);

    check!(SlintKey::F1, 0x70, None);
    check!(SlintKey::F2, 0x71, None);
    check!(SlintKey::F3, 0x72, None);
    check!(SlintKey::F4, 0x73, None);
    check!(SlintKey::F5, 0x74, None);
    check!(SlintKey::F6, 0x75, None);
    check!(SlintKey::F7, 0x76, None);
    check!(SlintKey::F8, 0x77, None);
    check!(SlintKey::F9, 0x78, None);
    check!(SlintKey::F10, 0x79, None);
    check!(SlintKey::F11, 0x7A, None);
    check!(SlintKey::F12, 0x7B, None);

    let mut chars = text.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        // On Linux (winit + Slint), Ctrl+A..Z can arrive as ASCII control characters
        // 0x01..=0x1A. Restore both the Windows VK code and printable letter so
        // Chromium dispatches accurate `event.key` / `event.keyCode` for web shortcuts.
        if ('\x01'..='\x1a').contains(&c) {
            let offset = c as u8 - 1;
            let vk = (b'A' + offset) as i32;
            let restored = if modifiers.shift {
                (b'A' + offset) as char
            } else {
                (b'a' + offset) as char
            };
            return (vk, Some(restored));
        }

        let vk = match c {
            'a'..='z' => (c as u8 - b'a' + b'A') as i32,
            'A'..='Z' | '0'..='9' | ' ' => c as i32,
            '!' => 0x31,
            '@' => 0x32,
            '#' => 0x33,
            '$' => 0x34,
            '%' => 0x35,
            '^' => 0x36,
            '&' => 0x37,
            '*' => 0x38,
            '(' => 0x39,
            ')' => 0x30,
            ';' | ':' => 0xBA,
            '=' | '+' => 0xBB,
            ',' | '<' => 0xBC,
            '-' | '_' => 0xBD,
            '.' | '>' => 0xBE,
            '/' | '?' => 0xBF,
            '`' | '~' => 0xC0,
            '[' | '{' => 0xDB,
            '\\' | '|' => 0xDC,
            ']' | '}' => 0xDD,
            '\'' | '"' => 0xDE,
            _ => 0,
        };
        return (vk, Some(c));
    }

    (0, None)
}

pub(crate) fn cursor_to_css(shape: &CursorShape) -> &'static str {
    match shape {
        CursorShape::Default => "default",
        CursorShape::Pointer => "pointer",
        CursorShape::Text => "text",
        CursorShape::Wait => "wait",
        CursorShape::Crosshair => "crosshair",
        CursorShape::Move => "move",
        CursorShape::NotAllowed => "not-allowed",
        CursorShape::Help => "help",
        CursorShape::Progress => "progress",
        CursorShape::ResizeNs => "ns-resize",
        CursorShape::ResizeEw => "ew-resize",
        CursorShape::ResizeNeSw => "nesw-resize",
        CursorShape::ResizeNwSe => "nwse-resize",
        CursorShape::ResizeAll => "move",
        CursorShape::Grab => "grab",
        CursorShape::Grabbing => "grabbing",
        CursorShape::ZoomIn => "zoom-in",
        CursorShape::ZoomOut => "zoom-out",
        CursorShape::Custom(name) if name == "none" => "none",
        _ => "default",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctrl_event(text: &str, shift: bool) -> SlintKeyEvent {
        let mut ev = SlintKeyEvent::default();
        ev.text = text.into();
        ev.modifiers.control = true;
        ev.modifiers.shift = shift;
        ev
    }

    #[test]
    fn restores_ascii_control_chars_for_web_shortcuts() {
        let buttons = MouseButtonState::default();
        // Ctrl+K arriving as ASCII 0x0B (VT)
        let events = key_to_cef(&ctrl_event("\x0b", false), true, &buttons);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].windows_key_code, b'K' as i32);
        assert_eq!(events[0].character, Some('k'));
        assert!(events[0].modifiers.ctrl);

        // Ctrl+Shift+K arriving as ASCII 0x0B with Shift
        let events = key_to_cef(&ctrl_event("\x0b", true), true, &buttons);
        assert_eq!(events[0].windows_key_code, b'K' as i32);
        assert_eq!(events[0].character, Some('K'));
        assert!(events[0].modifiers.shift);
    }

    #[test]
    fn maps_punctuation_vk_codes_for_web_shortcuts() {
        let buttons = MouseButtonState::default();
        let slash = key_to_cef(&ctrl_event("/", false), true, &buttons);
        assert_eq!(slash[0].windows_key_code, 0xBF);
        assert_eq!(slash[0].character, Some('/'));

        let mut qmark_ev = SlintKeyEvent::default();
        qmark_ev.text = "?".into();
        qmark_ev.modifiers.shift = true;
        let qmark = key_to_cef(&qmark_ev, true, &buttons);
        assert_eq!(qmark[0].windows_key_code, 0xBF);
        assert_eq!(qmark[0].character, Some('?'));
    }
}
