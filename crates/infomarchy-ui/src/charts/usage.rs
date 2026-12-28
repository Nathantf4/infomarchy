//! USAGE & LIMITS (UI_SPEC §5.7): provider selector pills (raw ids for unknown),
//! `TOKENS` / `≈ $ VALUE` toggle, `PERCENT` / `FORECAST` toggle, GPU-cached
//! 7-day multi-series line Canvas with 3 horizontal gridlines + Y-axis labels +
//! day hover breakdown, per-provider summary + lifetime cache/value line,
//! per-model share meters, and 5h/7d rate-limit bars with reset countdown and
//! forecast (`learning` on young/malformed windows; >60% yellow, >85% red).

use iced::alignment::Vertical;
use iced::mouse;
use iced::widget::canvas::{self, Action, Cache, Event, Geometry, Path, Stroke, Text};
use iced::widget::{canvas as canvas_widget, column, row, space, text, Row};
use iced::{Alignment, Color, Element, Length, Pixels, Point, Rectangle, Renderer, Theme};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::usage::{ProviderUsage, UsageLimit, UsageLimits};
use infomarchy_core::OmarchyTheme;

use crate::charts::{
    chip_tag, elided_meter, fmt_money, fmt_tokens, fmt_until, provider_label,
};
use crate::common::{color, Effect, ViewCtx};
use crate::widgets::{card, elide_right, MONO, MONO_BOLD};

#[derive(Debug, Default)]
pub struct UsageUi {
    pub cache: Cache,
    /// Selected provider filter (`None` = show all ready providers).
    pub provider: Option<String>,
    /// `false` = `TOKENS`, `true` = `≈ $ VALUE`.
    pub value_mode: bool,
    /// `false` = `PERCENT`, `true` = `FORECAST`.
    pub percent_mode: bool,
    /// Hovered day index (`0..7`) on the 7-day trend chart.
    pub hovered_day: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    SelectProvider(String),
    ToggleMetric,
    TogglePercent,
    HoverDay(Option<usize>),
}

pub fn update(ui: &mut UsageUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let _ = ctx;
    match msg {
        Msg::SelectProvider(p) => {
            if ui.provider.as_deref() == Some(p.as_str()) {
                ui.provider = None;
            } else {
                ui.provider = Some(p);
            }
            ui.cache.clear();
        }
        Msg::ToggleMetric => {
            ui.value_mode = !ui.value_mode;
            ui.cache.clear();
        }
        Msg::TogglePercent => {
            ui.percent_mode = !ui.percent_mode;
            ui.cache.clear();
        }
        Msg::HoverDay(d) => {
            if ui.hovered_day != d {
                ui.hovered_day = d;
                ui.cache.clear();
            }
        }
    }
    Effect::None
}

/// Limit bar tone (UI_SPEC §2.2 thresholds): >0.85 red, >0.60 yellow, else provider tone.
pub fn limit_tone(theme: &OmarchyTheme, percent: f64, provider_tone: Rgba) -> Rgba {
    if percent > 0.85 {
        theme.red
    } else if percent > 0.60 {
        theme.yellow
    } else {
        provider_tone
    }
}

/// Window duration in ms for a rate-limit label (`ai-ops.ts:usageWindowMs`).
pub fn usage_window_ms(label: &str) -> i64 {
    let lower = label.to_ascii_lowercase();
    if lower.contains("week") || lower.contains("7-day") {
        7 * 86_400_000
    } else if lower.contains("session") || lower.contains("5-hour") {
        5 * 3_600_000
    } else {
        0
    }
}

/// Pure forecast math (`ai-ops.ts:forecastPercent`). Returns `None` (`"learning"`)
/// on unknown windows, negative/malformed remaining time, or windows <3% elapsed.
pub fn forecast_percent(percent: f64, remaining_ms: i64, window_ms: i64) -> Option<f64> {
    if !percent.is_finite() || percent < 0.0 || remaining_ms < 0 || window_ms <= 0 {
        return None;
    }
    let elapsed = (window_ms - remaining_ms) as f64;
    let duration = window_ms as f64;
    if elapsed < duration * 0.03 {
        return None;
    }
    Some((percent * duration / elapsed).max(0.0))
}

/// Projected fraction at reset for a `UsageLimit`: uses collector's `forecast`
/// when present, otherwise computes from `resets_at` and `now_ms`.
pub fn limit_forecast(limit: &UsageLimit, now_ms: i64) -> Option<f64> {
    if let Some(f) = limit.forecast {
        return f.is_finite().then_some(f.max(0.0));
    }
    let label = if !limit.label.is_empty() {
        limit.label.as_str()
    } else {
        limit.title.as_str()
    };
    let window = usage_window_ms(label);
    if window <= 0 || limit.resets_at.is_empty() {
        return None;
    }
    let resets_ms = parse_iso_ms(&limit.resets_at)?;
    forecast_percent(limit.percent, resets_ms - now_ms, window)
}

pub fn parse_iso_ms(iso: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(iso.trim())
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// Blended lifetime $/token rate for scaling daily tokens to estimated USD.
pub fn blended_rate(u: &ProviderUsage) -> Option<f64> {
    let lifetime = u.value.lifetime?;
    let total = u.value.totals.total();
    if !lifetime.is_finite() || total == 0 {
        return None;
    }
    Some(lifetime / total as f64)
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrendSeries {
    pub provider: String,
    pub points: Vec<f64>,
    pub tone: Rgba,
}

/// Build the 7-day trend series for all visible ready providers.
pub fn build_trend_series(
    usage: &UsageLimits,
    theme: &OmarchyTheme,
    provider_filter: Option<&str>,
    value_mode: bool,
) -> Vec<TrendSeries> {
    let mut out = Vec::new();
    for (k, u) in usage {
        if !u.ready {
            continue;
        }
        if let Some(f) = provider_filter
            && f != k
        {
            continue;
        }
        let daily: Vec<u64> = if !u.daily_tokens.is_empty() {
            u.daily_tokens.clone()
        } else {
            u.recent_days.iter().map(|d| d.message_count).collect()
        };
        if !daily.iter().any(|&v| v > 0) {
            continue;
        }
        let points: Vec<f64> = if value_mode {
            let Some(rate) = blended_rate(u) else { continue };
            daily.iter().map(|&v| v as f64 * rate).collect()
        } else {
            daily.iter().map(|&v| v as f64).collect()
        };
        out.push(TrendSeries {
            provider: k.clone(),
            points,
            tone: theme.provider_color(k),
        });
    }
    out
}

/// Format `YYYY-MM-DD` as `MM-DD`.
pub fn short_day_label(days: &[String], index: usize) -> String {
    let Some(raw) = days.get(index) else {
        return String::new();
    };
    let parts: Vec<&str> = raw.split('-').collect();
    if parts.len() == 3 {
        format!("{}-{}", parts[1], parts[2])
    } else {
        raw.clone()
    }
}

/// Nearest day index for pointer `x` inside the trend canvas.
pub fn hit_test_day(x: f32, bounds_width: f32, label_w: f32, n_days: usize) -> Option<usize> {
    if n_days == 0 {
        return None;
    }
    if n_days == 1 {
        return Some(0);
    }
    let plot = (bounds_width - label_w - 2.0).max(1.0);
    let t = ((x - label_w) / plot * (n_days - 1) as f32).round();
    Some(t.clamp(0.0, (n_days - 1) as f32) as usize)
}

struct TrendCanvas<'a> {
    cache: &'a Cache,
    series: Vec<TrendSeries>,
    hovered: Option<usize>,
    value_mode: bool,
    fs: f32,
    cap_px: f32,
    fg: Color,
    faint: Color,
    grid_col: Color,
}

impl TrendCanvas<'_> {
    fn fmt_val(&self, v: f64) -> String {
        if self.value_mode {
            fmt_money(v)
        } else {
            fmt_tokens(v)
        }
    }
}

impl canvas::Program<Msg> for TrendCanvas<'_> {
    type State = ();

    fn update(
        &self,
        _state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Msg>> {
        let n = self.series.first().map_or(0, |s| s.points.len());
        if n == 0 {
            return None;
        }
        let label_w = (38.0 * self.fs).round();
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let next = cursor
                    .position_in(bounds)
                    .and_then(|p| hit_test_day(p.x, bounds.width, label_w, n));
                if next != self.hovered {
                    return Some(Action::publish(Msg::HoverDay(next)));
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) if self.hovered.is_some() => {
                return Some(Action::publish(Msg::HoverDay(None)));
            }
            _ => {}
        }
        None
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let geo = self.cache.draw(renderer, bounds.size(), |frame| {
            let n = self.series.first().map_or(0, |s| s.points.len());
            if n == 0 || bounds.width <= 40.0 || bounds.height <= 12.0 {
                return;
            }
            let left = (38.0 * self.fs).round();
            let top = (7.0 * self.fs).round();
            let bottom = (bounds.height - 4.0).max(top + 2.0);
            let plot = (bounds.width - left - 2.0).max(1.0);
            let span_y = (bottom - top).max(1.0);

            let max_val = self
                .series
                .iter()
                .flat_map(|s| s.points.iter().copied())
                .fold(0.0_f64, f64::max)
                .max(1e-9);

            // 3 horizontal gridlines + left Y-axis labels (max, max/2, 0)
            for t in 0..3 {
                let y = top + span_y * (t as f32) / 2.0;
                let line = Path::line(Point::new(left, y), Point::new(bounds.width, y));
                frame.stroke(&line, Stroke::default().with_color(self.grid_col).with_width(1.0));
                let val = if t == 2 { 0.0 } else { max_val * (1.0 - t as f64 / 2.0) };
                frame.fill_text(Text {
                    content: self.fmt_val(val),
                    position: Point::new(0.0, y),
                    color: self.faint,
                    size: Pixels(self.cap_px),
                    font: MONO,
                    align_y: Vertical::Center,
                    ..Text::default()
                });
            }

            let x_at = |i: usize| -> f32 {
                if n == 1 {
                    left + plot / 2.0
                } else {
                    left + (i as f32) * plot / (n - 1) as f32
                }
            };
            let y_at = |v: f64| -> f32 { bottom - ((v / max_val).clamp(0.0, 1.0) as f32) * span_y };

            let fill_area = self.series.len() <= 3 && n > 1;
            for s in &self.series {
                let tone = color(s.tone);
                let line_path = Path::new(|b| {
                    for i in 0..n {
                        let v = s.points.get(i).copied().unwrap_or(0.0);
                        let pt = Point::new(x_at(i), y_at(v));
                        if i == 0 {
                            b.move_to(pt);
                        } else {
                            b.line_to(pt);
                        }
                    }
                });
                if fill_area {
                    let area = Path::new(|b| {
                        for i in 0..n {
                            let v = s.points.get(i).copied().unwrap_or(0.0);
                            let pt = Point::new(x_at(i), y_at(v));
                            if i == 0 {
                                b.move_to(pt);
                            } else {
                                b.line_to(pt);
                            }
                        }
                        b.line_to(Point::new(left + plot, bottom));
                        b.line_to(Point::new(left, bottom));
                        b.close();
                    });
                    frame.fill(&area, Color { a: 0.08, ..tone });
                }
                frame.stroke(&line_path, Stroke::default().with_color(tone).with_width(2.0));
            }

            if let Some(h) = self.hovered.filter(|&h| h < n) {
                let hx = x_at(h);
                let guide = Path::line(Point::new(hx, top), Point::new(hx, bottom));
                frame.stroke(
                    &guide,
                    Stroke::default()
                        .with_color(Color { a: 0.35, ..self.fg })
                        .with_width(1.0),
                );
                for s in &self.series {
                    let v = s.points.get(h).copied().unwrap_or(0.0);
                    let dot = Path::circle(Point::new(hx, y_at(v)), 3.0);
                    frame.fill(&dot, color(s.tone));
                }
            }
        });
        vec![geo]
    }
}

pub fn view<'a>(ui: &'a UsageUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let t = ctx.theme;
    let fs = t.font_scale;
    let cap_px = ctx.px(font::CAPTION);
    let body_px = ctx.px(font::BODY);
    let body_sm_px = ctx.px(font::BODY_SMALL);
    let sp_xs = ctx.sp(spacing::XS);
    let sp_md = ctx.sp(spacing::MD);
    let inner_w = (ctx.width - ctx.sp(spacing::XL) * 2.0).max(240.0);

    let usage = &ctx.snapshot.ai.usage;
    let hint = if usage.is_empty() {
        "enable the Agents bar widget"
    } else {
        "via omarchy agents"
    };

    let ready_keys: Vec<&String> = usage
        .iter()
        .filter(|(_, u)| u.ready)
        .map(|(k, _)| k)
        .collect();

    // ---- Chip selector row (Flow/Wrap) ----
    let mut chips: Vec<Element<'a, Msg>> = Vec::new();
    for k in &ready_keys {
        let active = ui.provider.as_deref().is_none_or(|f| f == k.as_str());
        let opacity = if active { 1.0 } else { 0.35 };
        chips.push(chip_tag(
            t,
            &provider_label(k),
            t.provider_color(k),
            opacity,
            None,
            Some(Msg::SelectProvider((*k).clone())),
        ));
    }
    chips.push(chip_tag(
        t,
        if ui.value_mode { "≈ $ VALUE" } else { "TOKENS" },
        if ui.value_mode { t.green } else { t.cyan },
        1.0,
        None,
        Some(Msg::ToggleMetric),
    ));
    chips.push(chip_tag(
        t,
        if ui.percent_mode { "FORECAST" } else { "PERCENT" },
        t.cyan,
        1.0,
        None,
        Some(Msg::TogglePercent),
    ));

    let mut content = column![
        Row::with_children(chips)
            .spacing(sp_xs)
            .wrap()
            .vertical_spacing(sp_xs),
    ]
    .spacing(sp_md)
    .width(Length::Fill);

    // ---- 7-day trend canvas + readout line ----
    let series = build_trend_series(usage, t, ui.provider.as_deref(), ui.value_mode);
    if !series.is_empty() {
        let days = &ctx.snapshot.ai.usage_days;
        let n = series[0].points.len();
        let fmt_v = |v: f64| if ui.value_mode { fmt_money(v) } else { fmt_tokens(v) };
        let readout_text = if let Some(h) = ui.hovered_day.filter(|&h| h < n) {
            let parts: Vec<String> = series
                .iter()
                .map(|s| format!("{} {}", provider_label(&s.provider), fmt_v(s.points[h])))
                .collect();
            let d_lbl = short_day_label(days, h);
            if d_lbl.is_empty() {
                parts.join(" · ")
            } else {
                format!("{d_lbl} · {}", parts.join(" · "))
            }
        } else {
            let parts: Vec<String> = series
                .iter()
                .map(|s| {
                    let sum: f64 = s.points.iter().sum();
                    format!("{} {}", provider_label(&s.provider), fmt_v(sum))
                })
                .collect();
            let first = short_day_label(days, 0);
            let last = short_day_label(days, n.saturating_sub(1));
            let span = if !first.is_empty() && !last.is_empty() {
                format!("{first} → {last} · ")
            } else {
                String::new()
            };
            format!(
                "{span}7d {}{}",
                parts.join(" · "),
                if ui.value_mode { " est." } else { "" }
            )
        };
        let readout_col = if ui.hovered_day.is_some() {
            t.foreground
        } else {
            t.text_faint()
        };

        let chart = TrendCanvas {
            cache: &ui.cache,
            series,
            hovered: ui.hovered_day,
            value_mode: ui.value_mode,
            fs,
            cap_px,
            fg: color(t.foreground),
            faint: color(t.text_faint()),
            grid_col: color(t.text_faint().alpha(0.35)),
        };

        content = content.push(
            column![
                canvas_widget(chart)
                    .width(Length::Fill)
                    .height(Length::Fixed((62.0 * fs).round())),
                text(elide_right(&readout_text, inner_w, cap_px))
                    .font(MONO)
                    .size(cap_px)
                    .color(color(readout_col)),
            ]
            .spacing(sp_xs)
            .width(Length::Fill),
        );
    }

    // ---- Per-provider detail blocks ----
    let shown_keys: Vec<&String> = ready_keys
        .iter()
        .copied()
        .filter(|k| ui.provider.as_deref().is_none_or(|f| f == k.as_str()))
        .collect();

    for k in shown_keys {
        let Some(u) = usage.get(k) else { continue };
        let tone = t.provider_color(k);
        let name = if u.name.is_empty() { k.as_str() } else { u.name.as_str() };

        // Today summary right side
        let mut today_parts = vec![format!("today {}p", u.today_prompts)];
        if u.today_sessions > 0 {
            today_parts.push(format!("{} sess", u.today_sessions));
        }
        if u.has_token_data {
            today_parts.push(format!("{} tok", fmt_tokens(u.today_total_tokens as f64)));
            if let Some(today_usd) = u.value.today {
                today_parts.push(format!("≈{}", fmt_money(today_usd)));
            }
        }
        let today_str = today_parts.join(" · ");

        let hdr = row![
            text(name.to_owned()).font(MONO_BOLD).size(body_px).color(color(tone)),
            text(u.tier_label.clone()).font(MONO).size(cap_px).color(color(t.text_faint())),
            space::horizontal(),
            text(elide_right(&today_str, inner_w * 0.65, cap_px))
                .font(MONO)
                .size(cap_px)
                .color(color(t.text_dim())),
        ]
        .spacing(ctx.sp(spacing::SM))
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let mut pcol = column![hdr].spacing(sp_xs).width(Length::Fill);

        // Lifetime token / cache / estimated API value / sessions line
        let life_total = u.value.totals.total();
        if life_total > 0 {
            let cache_pct = (100.0 * u.value.totals.cache_read_input_tokens as f64 / life_total as f64).round();
            let mut lparts = vec![
                format!("lifetime {} tok", fmt_tokens(life_total as f64)),
                format!("{cache_pct:.0}% cache reads"),
            ];
            if let Some(usd) = u.value.lifetime {
                if u.value.priced_share < 0.999 {
                    lparts.push(format!(
                        "≈{} ({:.0}% priced) est.",
                        fmt_money(usd),
                        (u.value.priced_share * 100.0).round()
                    ));
                } else {
                    lparts.push(format!("≈{} est.", fmt_money(usd)));
                }
            } else {
                lparts.push("unpriced".to_owned());
            }
            if u.total_sessions > 0 {
                lparts.push(format!("{} sessions", u.total_sessions));
            }
            pcol = pcol.push(
                text(elide_right(&lparts.join(" · "), inner_w, cap_px))
                    .font(MONO)
                    .size(cap_px)
                    .color(color(t.text_faint())),
            );
        }

        // Per-model breakdown meters
        for m in u.models.iter().filter(|m| m.share > 0.0 || m.sessions > 0) {
            let val = if u.has_token_data {
                format!(
                    "{} tok  ·  {:.0}%",
                    fmt_tokens(m.today_tokens as f64),
                    (m.share * 100.0).round()
                )
            } else {
                format!("{} sess", m.sessions)
            };
            let frac = if u.has_token_data { m.share as f32 } else { 0.0 };
            pcol = pcol.push(elided_meter(t, &m.id, &val, frac, tone, inner_w));
        }

        // Optional status line when provider has no limits
        if !u.usage_status_text.is_empty() && u.limits.is_empty() {
            pcol = pcol.push(
                text(elide_right(&u.usage_status_text, inner_w, cap_px))
                    .font(MONO)
                    .size(cap_px)
                    .color(color(t.text_faint())),
            );
        }

        // Rate-limit meters (5h / 7d / model-specific)
        for l in &u.limits {
            let lbl = if !l.label.is_empty() {
                l.label.as_str()
            } else {
                l.title.as_str()
            };
            let primary = if ui.percent_mode {
                match limit_forecast(l, ctx.now_ms) {
                    Some(proj) => format!("→ {:.0}% at reset", (proj * 100.0).round()),
                    None => "learning".to_owned(),
                }
            } else {
                format!("{:.0}%", (l.percent * 100.0).round())
            };
            let reset_tail = if !l.resets_at.is_empty() {
                parse_iso_ms(&l.resets_at)
                    .map(|ms| format!("  ↻ {}", fmt_until(ms, ctx.now_ms)))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let val = format!("{primary}{reset_tail}");
            pcol = pcol.push(elided_meter(
                t,
                lbl,
                &val,
                l.percent as f32,
                limit_tone(t, l.percent, tone),
                inner_w,
            ));
        }

        content = content.push(pcol);
    }

    if usage.is_empty() {
        content = content.push(
            text("no usage cache yet")
                .font(MONO)
                .size(body_sm_px)
                .color(color(t.text_faint())),
        );
    }

    card(t, "USAGE & LIMITS", hint, content.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::usage::{TokenUsage, UsageValue};

    #[test]
    fn forecast_math_matches_ai_ops() {
        assert_eq!(usage_window_ms("Weekly (7-day)"), 7 * 86_400_000);
        assert_eq!(usage_window_ms("5-hour session"), 5 * 3_600_000);
        assert_eq!(usage_window_ms("Unknown"), 0);

        let w = 5 * 3_600_000;
        // 50% elapsed, 40% used -> 80% at reset
        let f = forecast_percent(0.40, w / 2, w).unwrap();
        assert!((f - 0.80).abs() < 1e-6);

        // Young window (<3% elapsed) -> None ("learning")
        assert_eq!(forecast_percent(0.10, w - (w as f64 * 0.02) as i64, w), None);

        // Past reset / negative remaining -> None ("learning")
        assert_eq!(forecast_percent(0.50, -1000, w), None);

        // Malformed resets_at -> None ("learning")
        let bad = UsageLimit {
            label: "Weekly (7-day)".into(),
            percent: 0.5,
            resets_at: "not-a-date".into(),
            ..Default::default()
        };
        assert_eq!(limit_forecast(&bad, 1_700_000_000_000), None);

        // Explicit collector forecast wins
        let pre = UsageLimit {
            label: "Weekly (7-day)".into(),
            percent: 0.5,
            forecast: Some(1.12),
            ..Default::default()
        };
        assert_eq!(limit_forecast(&pre, 0), Some(1.12));
    }

    #[test]
    fn limit_tone_thresholds() {
        let t = OmarchyTheme::default();
        assert_eq!(limit_tone(&t, 0.59, t.yellow), t.yellow);
        assert_eq!(limit_tone(&t, 0.60, t.cyan), t.cyan);
        assert_eq!(limit_tone(&t, 0.61, t.cyan), t.yellow);
        assert_eq!(limit_tone(&t, 0.85, t.cyan), t.yellow);
        assert_eq!(limit_tone(&t, 0.86, t.cyan), t.red);
    }

    #[test]
    fn trend_series_drops_unpriced_in_value_mode() {
        let t = OmarchyTheme::default();
        let mut usage = UsageLimits::new();
        usage.insert(
            "claude".into(),
            ProviderUsage {
                ready: true,
                daily_tokens: vec![100, 200, 300],
                value: UsageValue {
                    lifetime: Some(10.0),
                    totals: TokenUsage { input_tokens: 1000, ..Default::default() },
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        usage.insert(
            "local".into(),
            ProviderUsage {
                ready: true,
                daily_tokens: vec![50, 50, 50],
                ..Default::default()
            },
        );

        let tok_series = build_trend_series(&usage, &t, None, false);
        assert_eq!(tok_series.len(), 2);

        let val_series = build_trend_series(&usage, &t, None, true);
        assert_eq!(val_series.len(), 1);
        assert_eq!(val_series[0].provider, "claude");
        assert!((val_series[0].points[1] - 2.0).abs() < 1e-6);

        assert_eq!(hit_test_day(38.0, 300.0, 38.0, 7), Some(0));
        assert_eq!(hit_test_day(298.0, 300.0, 38.0, 7), Some(6));
    }
}
