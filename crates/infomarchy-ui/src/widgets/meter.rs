//! Meter: label (bodySmall dim) · value (bodySmall fg, right) over a
//! `max(3, 4·fs)` px rounded bar (track `fg@0.10`, fill tone), plus threshold
//! colour helpers (yellow > 60 %, red > 85 %) and animation easing curves.

use std::f32::consts::PI;

use iced::widget::{column, container, row, space, text};
use iced::{Border, Element, Length};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::OmarchyTheme;

use crate::common::color;
use crate::widgets::elide::elide_right;
use crate::widgets::MONO;

/// Easing: cubic ease-out (`400 ms` meter width transitions, UI_SPEC §3).
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Easing: back ease-out (`170 ms` drag snap-back, UI_SPEC §4.4).
pub fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    const C1: f32 = 1.70158;
    const C3: f32 = C1 + 1.0;
    1.0 + C3 * (t - 1.0).powi(3) + C1 * (t - 1.0).powi(2)
}

/// Easing: sine ease-in-out (`1200 ms` breathing glow/chip, UI_SPEC §3).
pub fn ease_in_out_sine(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    0.5 - 0.5 * (PI * t).cos()
}

/// Interpolate a meter fraction with [`ease_out_cubic`].
pub fn tween_fraction(from: f32, to: f32, elapsed_ms: f32, duration_ms: f32) -> f32 {
    if !duration_ms.is_finite() || duration_ms <= 0.0 {
        return to.clamp(0.0, 1.0);
    }
    let t = ease_out_cubic(elapsed_ms / duration_ms);
    (from + (to - from) * t).clamp(0.0, 1.0)
}

/// Pick tone by threshold: `> crit_gt` → red, `> warn_gt` → yellow, else `base`.
pub fn threshold_tone(theme: &OmarchyTheme, fraction: f32, base: Rgba, warn_gt: f32, crit_gt: f32) -> Rgba {
    if !fraction.is_finite() {
        return base;
    }
    if fraction > crit_gt {
        theme.red
    } else if fraction > warn_gt {
        theme.yellow
    } else {
        base
    }
}

/// Usage limit bar colour rule (UI_SPEC §2.2): `> 0.85` red, `> 0.60` yellow,
/// otherwise the provider's tone.
pub fn usage_limit_tone(theme: &OmarchyTheme, fraction: f32, provider_tone: Rgba) -> Rgba {
    threshold_tone(theme, fraction, provider_tone, 0.60, 0.85)
}

fn bar_widget<'a, M: 'a>(track_rgba: Rgba, fill_rgba: Rgba, height: f32, fraction: f32) -> Element<'a, M> {
    let f = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    let filled = (f * 1000.0).round() as u16;
    let track = color(track_rgba);
    let fill = color(fill_rgba);
    let radius = height / 2.0;

    if filled == 0 {
        return container(space().width(Length::Fill).height(height))
            .width(Length::Fill)
            .style(move |_t| container::Style {
                background: Some(track.into()),
                border: Border { radius: radius.into(), ..Default::default() },
                ..Default::default()
            })
            .into();
    }
    if filled >= 1000 {
        return container(space().width(Length::Fill).height(height))
            .width(Length::Fill)
            .style(move |_t| container::Style {
                background: Some(fill.into()),
                border: Border { radius: radius.into(), ..Default::default() },
                ..Default::default()
            })
            .into();
    }

    let fill_part = container(space().height(height))
        .width(Length::FillPortion(filled))
        .style(move |_t| container::Style {
            background: Some(fill.into()),
            border: Border { radius: radius.into(), ..Default::default() },
            ..Default::default()
        });
    let rest_part = space().width(Length::FillPortion(1000 - filled)).height(height);
    container(row![fill_part, rest_part])
        .width(Length::Fill)
        .style(move |_t| container::Style {
            background: Some(track.into()),
            border: Border { radius: radius.into(), ..Default::default() },
            ..Default::default()
        })
        .into()
}

/// Standard desk Meter: label (bodySmall dim) · value (bodySmall fg) over rounded bar.
pub fn meter<'a, M: 'a>(theme: &OmarchyTheme, label: &str, value: &str, fraction: f32, tone: Rgba) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let h = (4.0 * theme.font_scale).round().max(3.0);
    let bar = bar_widget(theme.meter_track(), tone, h, fraction);
    column![
        row![
            text(label.to_owned())
                .font(MONO)
                .size(theme.font_px(font::BODY_SMALL))
                .color(color(theme.text_dim())),
            space::horizontal(),
            text(value.to_owned())
                .font(MONO)
                .size(theme.font_px(font::BODY_SMALL))
                .color(color(theme.foreground)),
        ]
        .spacing(spacing::SM * s),
        bar,
    ]
    .spacing(spacing::XS * s)
    .width(Length::Fill)
    .into()
}

/// Meter with automatic monospace elision when constrained to `width` px
/// (matches QML's 55 % / 70 % max-width bounds so dense 2-col grids never wrap).
pub fn meter_elided<'a, M: 'a>(
    theme: &OmarchyTheme,
    label: &str,
    value: &str,
    width: f32,
    fraction: f32,
    tone: Rgba,
) -> Element<'a, M> {
    let font_px = theme.font_px(font::BODY_SMALL);
    let gap = spacing::SM * theme.spacing_scale * theme.font_scale;
    let usable = (width - gap).max(20.0);
    let val_max = usable * 0.70;
    let val_elided = elide_right(value, val_max, font_px);
    let val_w = crate::widgets::elide::measure_width(&val_elided, font_px);
    let lbl_max = (usable - val_w).max(usable * 0.30).min(usable * 0.55);
    let lbl_elided = elide_right(label, lbl_max, font_px);
    meter(theme, &lbl_elided, &val_elided, fraction, tone)
}

/// Compact track-only bar (`fg@0.08` track) for PROCESSES CPU%/SM% and per-core cells.
pub fn mini_bar<'a, M: 'a>(theme: &OmarchyTheme, fraction: f32, tone: Rgba) -> Element<'a, M> {
    let h = (4.0 * theme.font_scale).round().max(3.0);
    bar_widget(theme.foreground.alpha(0.08), tone, h, fraction)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_thresholds_match_spec() {
        let t = OmarchyTheme::default();
        let base = t.cyan;
        assert_eq!(usage_limit_tone(&t, 0.0, base), base);
        assert_eq!(usage_limit_tone(&t, 0.60, base), base);
        assert_eq!(usage_limit_tone(&t, 0.61, base), t.yellow);
        assert_eq!(usage_limit_tone(&t, 0.85, base), t.yellow);
        assert_eq!(usage_limit_tone(&t, 0.86, base), t.red);
    }

    #[test]
    fn easing_endpoints_and_monotonicity() {
        assert!((ease_out_cubic(0.0) - 0.0).abs() < 1e-6);
        assert!((ease_out_cubic(1.0) - 1.0).abs() < 1e-6);
        assert!(ease_out_cubic(0.5) > 0.5);
        assert!((ease_in_out_sine(0.0) - 0.0).abs() < 1e-6);
        assert!((ease_in_out_sine(0.5) - 0.5).abs() < 1e-6);
        assert!((ease_in_out_sine(1.0) - 1.0).abs() < 1e-6);
        assert!((ease_out_back(1.0) - 1.0).abs() < 1e-5);
        assert!(ease_out_back(0.6) > 1.0, "OutBack overshoots before settling");
    }

    #[test]
    fn tween_clamps() {
        assert!((tween_fraction(0.2, 0.8, 0.0, 400.0) - 0.2).abs() < 1e-5);
        assert!((tween_fraction(0.2, 0.8, 400.0, 400.0) - 0.8).abs() < 1e-5);
        assert!((tween_fraction(0.2, 0.8, 999.0, 400.0) - 0.8).abs() < 1e-5);
    }
}
