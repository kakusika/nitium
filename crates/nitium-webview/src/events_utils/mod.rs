// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: MIT

mod key_event_util;
mod pointer_event_util;
mod url_event_util;
mod wheel_event_util;

pub use key_event_util::convert_slint_key_event_to_servo_input_event;
pub use pointer_event_util::convert_slint_pointer_event_to_servo_input_event;
pub use url_event_util::parse_servo_url;
pub use wheel_event_util::convert_slint_scroll_event_to_servo_input_event;

use servo::Modifiers;
use slint::language::KeyboardModifiers;

/// The keyboard modifiers Slint reports, in Servo's terms.
fn servo_modifiers(modifiers: &KeyboardModifiers) -> Modifiers {
    let mut mods = Modifiers::empty();
    if modifiers.control {
        mods.insert(Modifiers::CONTROL);
    }
    if modifiers.shift {
        mods.insert(Modifiers::SHIFT);
    }
    if modifiers.alt {
        mods.insert(Modifiers::ALT);
    }
    if modifiers.meta {
        mods.insert(Modifiers::META);
    }
    mods
}
