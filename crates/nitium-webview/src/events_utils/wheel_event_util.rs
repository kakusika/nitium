use slint::language::PointerScrollEvent;

use servo::{InputEvent, WebViewPoint, WheelDelta, WheelEvent, WheelMode};

/// A Slint scroll event as a Servo `wheel` input event.
///
/// Slint reports the delta in logical pixels, positive when the content should move down
/// to reveal what is above; Servo takes device pixels with the same orientation.
/// `scale_factor` converts between the two.
pub fn convert_slint_scroll_event_to_servo_input_event(
    event: &PointerScrollEvent,
    point: WebViewPoint,
    scale_factor: f32,
) -> InputEvent {
    let delta = WheelDelta {
        x: f64::from(event.delta_x * scale_factor),
        y: f64::from(event.delta_y * scale_factor),
        z: 0.0,
        mode: WheelMode::DeltaPixel,
    };
    let modifiers = super::servo_modifiers(&event.modifiers);
    InputEvent::Wheel(WheelEvent::new(delta, point, modifiers))
}
