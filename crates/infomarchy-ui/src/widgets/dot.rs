//! Status dots (8×8 / 9×9) and smooth pulse/breathing phase helpers.
//!
//! * Busy dot: linear 1.0 → 0.2 → 1.0, 700 ms each way (UI_SPEC §5.1).
//! * Card glow / NEXT ACTIONS chip: `InOutSine`, 1200 ms each way (UI_SPEC §3).

use std::time::Instant;

use iced::widget::{container, space};
use iced::{Border, Element};
use infomarchy_core::theme::Rgba;

use crate::common::color;
use crate::widgets::meter::ease_in_out_sine;

/// Linear triangle-wave opacity between `min_alpha` and `max_alpha` with
/// `half_period_ms` per direction (e.g. 700 ms for busy dots).
pub fn pulse_alpha(anim_epoch: Instant, half_period_ms: f32, min_alpha: f32, max_alpha: f32) -> f32 {
    pulse_alpha_at(anim_epoch.elapsed().as_secs_f32() * 1000.0, half_period_ms, min_alpha, max_alpha)
}

/// Pure testable variant of [`pulse_alpha`] taking elapsed milliseconds.
pub fn pulse_alpha_at(elapsed_ms: f32, half_period_ms: f32, min_alpha: f32, max_alpha: f32) -> f32 {
    if !elapsed_ms.is_finite() || !half_period_ms.is_finite() || half_period_ms <= 0.0 {
        return max_alpha;
    }
    let period = half_period_ms * 2.0;
    let phase = (elapsed_ms.rem_euclid(period)) / half_period_ms; // 0..2
    // Start at max (1.0), drop to min (0.2) at phase=1, return to max at phase=2
    let t = if phase <= 1.0 { 1.0 - phase } else { phase - 1.0 };
    min_alpha + (max_alpha - min_alpha) * t.clamp(0.0, 1.0)
}

/// Smooth `InOutSine` wave between `min_alpha` and `max_alpha` with
/// `half_period_ms` per direction (e.g. 1200 ms for card glow / chip breath).
pub fn breathe_alpha(anim_epoch: Instant, half_period_ms: f32, min_alpha: f32, max_alpha: f32) -> f32 {
    breathe_alpha_at(anim_epoch.elapsed().as_secs_f32() * 1000.0, half_period_ms, min_alpha, max_alpha)
}

/// Pure testable variant of [`breathe_alpha`] taking elapsed milliseconds.
pub fn breathe_alpha_at(elapsed_ms: f32, half_period_ms: f32, min_alpha: f32, max_alpha: f32) -> f32 {
    if !elapsed_ms.is_finite() || !half_period_ms.is_finite() || half_period_ms <= 0.0 {
        return max_alpha;
    }
    let period = half_period_ms * 2.0;
    let phase = (elapsed_ms.rem_euclid(period)) / half_period_ms; // 0..2
    let u = if phase <= 1.0 { phase } else { 2.0 - phase }; // 0..1..0
    let eased = ease_in_out_sine(u);
    min_alpha + (max_alpha - min_alpha) * eased.clamp(0.0, 1.0)
}

/// Solid circular status dot.
pub fn status_dot<'a, M: 'a>(tone: Rgba, size: f32) -> Element<'a, M> {
    let c = color(tone);
    container(space().width(size).height(size))
        .style(move |_t| container::Style {
            background: Some(c.into()),
            border: Border { radius: (size / 2.0).into(), ..Default::default() },
            ..Default::default()
        })
        .into()
}

/// Status dot that pulses (1.0 ↔ 0.2, 700 ms each way) while `busy` is true.
pub fn pulsing_dot<'a, M: 'a>(tone: Rgba, size: f32, busy: bool, anim_epoch: Instant) -> Element<'a, M> {
    let alpha = if busy {
        tone.a * pulse_alpha(anim_epoch, 700.0, 0.2, 1.0)
    } else {
        tone.a
    };
    status_dot(tone.alpha(alpha), size)
}

/// Hollow 1 px-bordered dot (used on the LOCAL AI selector row, UI_SPEC §5.8).
pub fn hollow_dot<'a, M: 'a>(border_tone: Rgba, size: f32) -> Element<'a, M> {
    let edge = color(border_tone);
    container(space().width(size).height(size))
        .style(move |_t| container::Style {
            background: None,
            border: Border { color: edge, width: 1.0, radius: (size / 2.0).into() },
            ..Default::default()
        })
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulse_bounds_and_symmetry() {
        assert!((pulse_alpha_at(0.0, 700.0, 0.2, 1.0) - 1.0).abs() < 1e-5);
        assert!((pulse_alpha_at(700.0, 700.0, 0.2, 1.0) - 0.2).abs() < 1e-5);
        assert!((pulse_alpha_at(1400.0, 700.0, 0.2, 1.0) - 1.0).abs() < 1e-5);
        assert!((pulse_alpha_at(350.0, 700.0, 0.2, 1.0) - 0.6).abs() < 1e-5);
    }

    #[test]
    fn breathe_bounds_and_midpoint() {
        assert!((breathe_alpha_at(0.0, 1200.0, 0.12, 0.42) - 0.12).abs() < 1e-5);
        assert!((breathe_alpha_at(1200.0, 1200.0, 0.12, 0.42) - 0.42).abs() < 1e-5);
        assert!((breathe_alpha_at(600.0, 1200.0, 0.12, 0.42) - 0.27).abs() < 1e-5);
        assert!((breathe_alpha_at(2400.0, 1200.0, 0.12, 0.42) - 0.12).abs() < 1e-5);
    }
}
