//! Meter: label (bodySmall dim) · value (bodySmall fg, right) over a
//! `max(3, 4·fs)` px rounded bar (track `fg@0.10`, fill tone) with a local
//! 400 ms `OutCubic` width transition (`Behavior on width`) that only requests
//! redraws while a bar's fraction is actively changing (0 % idle CPU).

use std::f32::consts::PI;
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::{tree, Tree};
use iced::advanced::{Clipboard, Renderer as _, Shell, Widget};
use iced::widget::{column, row, space, text};
use iced::{mouse, window, Background, Border, Color, Element, Event, Length, Rectangle, Shadow, Size, Theme};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::OmarchyTheme;

use crate::common::color;
use crate::widgets::elide::elide_right;
use crate::widgets::MONO;

const METER_TWEEN_DURATION: Duration = Duration::from_millis(400);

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

#[derive(Debug, Clone, Copy)]
struct BarTweenState {
    initialized: bool,
    from: f32,
    to: f32,
    displayed: f32,
    started: Option<Instant>,
}

impl Default for BarTweenState {
    fn default() -> Self {
        Self { initialized: false, from: 0.0, to: 0.0, displayed: 0.0, started: None }
    }
}

impl BarTweenState {
    fn sync_target(&mut self, target: f32, now: Instant) -> bool {
        let target = if target.is_finite() { target.clamp(0.0, 1.0) } else { 0.0 };
        if !self.initialized {
            self.initialized = true;
            self.from = target;
            self.to = target;
            self.displayed = target;
            self.started = None;
            return false;
        }
        if (self.to - target).abs() >= 0.002 {
            self.from = self.displayed;
            self.to = target;
            self.started = Some(now);
            return true;
        }
        if let Some(started) = self.started {
            let elapsed = now.saturating_duration_since(started);
            if elapsed >= METER_TWEEN_DURATION {
                self.displayed = self.to;
                self.started = None;
                return false;
            }
            self.displayed = tween_fraction(
                self.from,
                self.to,
                elapsed.as_secs_f32() * 1000.0,
                METER_TWEEN_DURATION.as_secs_f32() * 1000.0,
            );
            return true;
        }
        self.displayed = self.to;
        false
    }
}

struct AnimatedBar {
    track: Color,
    fill: Color,
    height: f32,
    fraction: f32,
    animate: bool,
}

impl<M> Widget<M, Theme, iced::Renderer> for AnimatedBar {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<BarTweenState>()
    }

    fn state(&self) -> tree::State {
        let f = if self.fraction.is_finite() { self.fraction.clamp(0.0, 1.0) } else { 0.0 };
        tree::State::new(BarTweenState {
            initialized: true,
            from: f,
            to: f,
            displayed: f,
            started: None,
        })
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fixed(self.height))
    }

    fn layout(&mut self, _tree: &mut Tree, _renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, Length::Fill, Length::Fixed(self.height))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        _viewport: &Rectangle,
    ) {
        if !self.animate {
            return;
        }
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            let state = tree.state.downcast_mut::<BarTweenState>();
            if state.sync_target(self.fraction, *now) {
                shell.request_redraw();
            }
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return;
        }
        let radius = bounds.height / 2.0;
        let frac = if self.animate {
            let state = tree.state.downcast_ref::<BarTweenState>();
            if state.started.is_some() {
                state.displayed
            } else if self.fraction.is_finite() {
                self.fraction.clamp(0.0, 1.0)
            } else {
                0.0
            }
        } else if self.fraction.is_finite() {
            self.fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };

        renderer.fill_quad(
            Quad {
                bounds,
                border: Border { radius: radius.into(), ..Default::default() },
                shadow: Shadow::default(),
                snap: true,
            },
            Background::Color(self.track),
        );

        let fill_w = (bounds.width * frac).clamp(0.0, bounds.width);
        if fill_w >= 0.5 {
            renderer.fill_quad(
                Quad {
                    bounds: Rectangle { width: fill_w, ..bounds },
                    border: Border { radius: radius.into(), ..Default::default() },
                    shadow: Shadow::default(),
                    snap: true,
                },
                Background::Color(self.fill),
            );
        }
    }
}

fn bar_widget<'a, M: 'a>(
    track_rgba: Rgba,
    fill_rgba: Rgba,
    height: f32,
    fraction: f32,
    animate: bool,
) -> Element<'a, M> {
    Element::new(AnimatedBar {
        track: color(track_rgba),
        fill: color(fill_rgba),
        height,
        fraction,
        animate,
    })
}

/// Standard desk Meter: label (bodySmall dim) · value (bodySmall fg) over a
/// 400 ms `OutCubic`-tweened rounded bar.
pub fn meter<'a, M: 'a>(theme: &OmarchyTheme, label: &str, value: &str, fraction: f32, tone: Rgba) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let h = (4.0 * theme.font_scale).round().max(3.0);
    let bar = bar_widget(theme.meter_track(), tone, h, fraction, true);
    column![
        row![
            text(label.to_owned())
                .font(MONO)
                .size(theme.font_px(font::BODY_SMALL))
                .color(color(theme.text_dim()))
                .wrapping(text::Wrapping::None),
            space::horizontal(),
            text(value.to_owned())
                .font(MONO)
                .size(theme.font_px(font::BODY_SMALL))
                .color(color(theme.foreground))
                .wrapping(text::Wrapping::None),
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

/// Compact static track-only bar (`fg@0.08` track) for PROCESSES CPU%/SM% and per-core cells.
pub fn mini_bar<'a, M: 'a>(theme: &OmarchyTheme, fraction: f32, tone: Rgba) -> Element<'a, M> {
    let h = (4.0 * theme.font_scale).round().max(3.0);
    bar_widget(theme.foreground.alpha(0.08), tone, h, fraction, false)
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
    fn bar_tween_state_stops_after_400ms() {
        let t0 = Instant::now();
        let mut s = BarTweenState::default();
        assert!(!s.sync_target(0.2, t0), "initial sample settles immediately");
        assert!((s.displayed - 0.2).abs() < 1e-5);

        // Change fraction → starts tween
        assert!(s.sync_target(0.8, t0 + Duration::from_millis(10)));
        assert!(s.sync_target(0.8, t0 + Duration::from_millis(210)));
        assert!(s.displayed > 0.5 && s.displayed < 0.8);

        // After 400 ms → settled, no further redraws requested
        assert!(!s.sync_target(0.8, t0 + Duration::from_millis(420)));
        assert!((s.displayed - 0.8).abs() < 1e-5);
    }
}
