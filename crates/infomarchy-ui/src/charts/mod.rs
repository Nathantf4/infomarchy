//! # Charts — owned by the **ui-charts** worker.
//!
//! USAGE & LIMITS (7-day trend Canvas + meters + forecast), ACTIVITY /
//! GITHUB / GITEA 7×24 interactive Canvas heatmaps (shared `heatmap`),
//! LOCAL AI controls, MACHINE (dual GPU), UPSTAIRS MACHINE, PROCESSES ·
//! BTOP + NVTOP, WHAT CHANGED + PROJECT HEALTH (`repo`).
//!
//! Contract with the shell: `view_*` render from [`ViewCtx`]; [`update`]
//! returns an [`Effect`]. Never import `crate::shell`. Canvas caches live in
//! [`State`]; call [`State::invalidate`] on palette change.

pub mod heatmap;
pub mod local_ai;
pub mod machine;
pub mod processes;
pub mod repo;
pub mod upstairs;
pub mod usage;

use std::cell::RefCell;

use iced::widget::canvas::{self, Geometry};
use iced::widget::text::Wrapping;
use iced::widget::{column, container, mouse_area, row, scrollable, space, text};
use iced::{Alignment, Border, Color, Element, Length, Renderer, Shadow, Size, Theme};
use infomarchy_core::machine::GpuRow;
use infomarchy_core::redact::ui_string;
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::{ActionResult, MachineStats, OmarchyTheme};

use crate::common::{color, Effect, ViewCtx};
use crate::widgets::{card, elide_right, MONO, MONO_BOLD};

/// Per-size `canvas::Cache` pool so multi-monitor rendering across differently
/// sized outputs (e.g. DP-1 portrait, DP-3 landscape, DP-2 mini) never thrashes
/// a single cache every frame. Bounded to `MAX_SIZE_CACHES` entries.
#[derive(Debug, Default)]
pub struct MultiSizeCache {
    entries: RefCell<Vec<((u32, u32), canvas::Cache)>>,
}

const MAX_SIZE_CACHES: usize = 8;

impl MultiSizeCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn draw<F>(&self, renderer: &Renderer, size: Size, draw_fn: F) -> Geometry
    where
        F: FnOnce(&mut canvas::Frame),
    {
        let key = (size.width.round().max(0.0) as u32, size.height.round().max(0.0) as u32);
        let mut entries = self.entries.borrow_mut();
        if let Some(pos) = entries.iter().position(|(k, _)| *k == key) {
            return entries[pos].1.draw(renderer, size, draw_fn);
        }
        if entries.len() >= MAX_SIZE_CACHES {
            entries.remove(0);
        }
        entries.push((key, canvas::Cache::new()));
        entries
            .last()
            .expect("just pushed cache")
            .1
            .draw(renderer, size, draw_fn)
    }

    pub fn clear(&self) {
        let entries = self.entries.borrow();
        for (_, c) in entries.iter() {
            c.clear();
        }
    }

    #[cfg(test)]
    fn insert_key_for_test(&self, w: u32, h: u32) {
        let mut entries = self.entries.borrow_mut();
        if entries.iter().any(|(k, _)| *k == (w, h)) {
            return;
        }
        if entries.len() >= MAX_SIZE_CACHES {
            entries.remove(0);
        }
        entries.push(((w, h), canvas::Cache::new()));
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.borrow().len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.borrow().is_empty()
    }
}

thread_local! {
    /// Mirror of `State::repo.expanded_change` so the stateless `view_changes(ctx)`
    /// export stays backward-compatible with `shell/layout.rs`.
    static EXPANDED_CHANGE_FALLBACK: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[derive(Debug, Default)]
pub struct State {
    pub usage: usage::UsageUi,
    pub activity: heatmap::HeatUi,
    pub github: heatmap::HeatUi,
    pub gitea: heatmap::HeatUi,
    pub processes: processes::ProcsUi,
    pub local_ai: local_ai::LocalAiUi,
    pub repo: repo::RepoUi,
}

impl State {
    /// Clear every canvas cache (theme switch, data change).
    pub fn invalidate(&mut self) {
        self.usage.cache.clear();
        self.activity.cache.clear();
        self.github.cache.clear();
        self.gitea.cache.clear();
    }

    /// `A` key: clear all heatmap filters.
    pub fn clear_heat_filters(&mut self) {
        for h in [&mut self.activity, &mut self.github, &mut self.gitea] {
            h.selected_cell = None;
            h.selected_series = None;
            h.cache.clear();
        }
    }

    /// Forward completed action results (e.g. Ollama load/unload) so busy
    /// spinners and status/error lines update immediately.
    pub fn on_action_done(&mut self, result: &ActionResult) {
        self.local_ai.on_action_done(result);
    }

    /// Active ACTIVITY heatmap drill-down filter `(cell_index, provider_id)`.
    pub fn activity_filter(&self) -> (Option<usize>, Option<&str>) {
        (self.activity.selected_cell, self.activity.selected_series.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Usage(usage::Msg),
    Heat(heatmap::Which, heatmap::Msg),
    Processes(processes::Msg),
    LocalAi(local_ai::Msg),
    Repo(repo::Msg),
}

pub fn update(state: &mut State, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::Usage(m) => usage::update(&mut state.usage, m, ctx),
        Msg::Heat(w, m) => {
            let ui = match w {
                heatmap::Which::Activity => &mut state.activity,
                heatmap::Which::Github => &mut state.github,
                heatmap::Which::Gitea => &mut state.gitea,
            };
            heatmap::update(ui, m, ctx)
        }
        Msg::Processes(m) => processes::update(&mut state.processes, m, ctx),
        Msg::LocalAi(m) => local_ai::update(&mut state.local_ai, m, ctx),
        Msg::Repo(m) => {
            let eff = repo::update(&mut state.repo, m, ctx);
            EXPANDED_CHANGE_FALLBACK.with(|cell| {
                *cell.borrow_mut() = state.repo.expanded_change.clone();
            });
            eff
        }
    }
}

pub fn view_usage<'a>(s: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    usage::view(&s.usage, ctx).map(Msg::Usage)
}

pub fn view_heatmap<'a>(s: &'a State, which: heatmap::Which, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let ui = match which {
        heatmap::Which::Activity => &s.activity,
        heatmap::Which::Github => &s.github,
        heatmap::Which::Gitea => &s.gitea,
    };
    heatmap::view(ui, which, ctx).map(move |m| Msg::Heat(which, m))
}

pub fn view_local_ai<'a>(s: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    local_ai::view(&s.local_ai, ctx).map(Msg::LocalAi)
}

pub fn view_machine<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    machine::view::<Msg>(ctx)
}

pub fn view_upstairs<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    upstairs::view::<Msg>(ctx)
}

pub fn view_processes<'a>(s: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    processes::view(&s.processes, ctx).map(Msg::Processes)
}

pub fn view_changes<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let expanded = EXPANDED_CHANGE_FALLBACK.with(|cell| cell.borrow().clone());
    repo::view_changes_with(expanded.as_deref(), ctx).map(Msg::Repo)
}

pub fn view_changes_state<'a>(s: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    repo::view_changes_with(s.repo.expanded_change.as_deref(), ctx).map(Msg::Repo)
}

pub fn view_projects<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    repo::view_projects(ctx).map(Msg::Repo)
}

// ---- shared formatting helpers (exact parity with InfoModel.qml) ------------

/// Format bytes as `B`/`K`/`M`/`G`/`T` (`InfoModel.bytes`).
pub fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 || v >= 100.0 {
        format!("{v:.0}{}", UNITS[i])
    } else {
        format!("{v:.1}{}", UNITS[i])
    }
}

/// Format bytes/sec as bits/sec (`b/s`, `Kb/s`, `Mb/s`, `Gb/s`; `InfoModel.rate`).
pub fn fmt_rate(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec < 0.0 {
        return "—".to_owned();
    }
    const UNITS: [&str; 4] = ["b", "Kb", "Mb", "Gb"];
    let mut v = bytes_per_sec * 8.0;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if v >= 100.0 {
        format!("{v:.0}{}/s", UNITS[i])
    } else {
        format!("{v:.1}{}/s", UNITS[i])
    }
}

/// Format duration in seconds as `Xd Yh`, `Xh Ym`, or `Xm` (`InfoModel.dur`).
pub fn fmt_dur(sec: f64) -> String {
    let s = if sec.is_finite() && sec > 0.0 { sec.floor() as u64 } else { 0 };
    let d = s / 86_400;
    let h = (s % 86_400) / 3_600;
    let m = (s % 3_600) / 60;
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

/// Format countdown until `target_ms` from `now_ms` (`InfoModel.until`).
pub fn fmt_until(target_ms: i64, now_ms: i64) -> String {
    let s = ((target_ms - now_ms).max(0) / 1000) as u64;
    if s < 60 {
        return "now".to_owned();
    }
    if s < 3_600 {
        return format!("{}m", s / 60);
    }
    if s < 86_400 {
        return format!("{}h {}m", s / 3_600, (s % 3_600) / 60);
    }
    format!("{}d {}h", s / 86_400, (s % 86_400) / 3_600)
}

/// Format an optional percentage as `"—"` or rounded `"N%"` (`InfoModel.pct`).
pub fn fmt_pct(v: Option<f64>) -> String {
    match v {
        Some(n) if n.is_finite() => format!("{:.0}%", n.round()),
        _ => "—".to_owned(),
    }
}

/// Format token counts as `B` / `M` / `K` / raw integer (`InfoModel.tokens`).
pub fn fmt_tokens(n: f64) -> String {
    let v = if n.is_finite() && n > 0.0 { n } else { 0.0 };
    if v >= 1e9 {
        format!("{:.1}B", v / 1e9)
    } else if v >= 1e6 {
        format!("{:.1}M", v / 1e6)
    } else if v >= 1e3 {
        format!("{:.0}K", v / 1e3)
    } else {
        format!("{:.0}", v)
    }
}

/// Format USD estimate (`InfoView.usageMoney`): `$1.2k`, `$140`, `$0.40`.
pub fn fmt_money(value: f64) -> String {
    let v = if value.is_finite() && value > 0.0 { value } else { 0.0 };
    if v >= 1000.0 {
        format!("${:.1}k", v / 1000.0)
    } else if v >= 100.0 {
        format!("${v:.0}")
    } else {
        format!("${v:.2}")
    }
}

/// Human provider label (`InfoModel.providerLabel`). Unknown providers keep
/// their sanitized raw id (e.g. `agy`, `local`).
pub fn provider_label(p: &str) -> String {
    match p {
        "claude" => "Claude".to_owned(),
        "kimi" => "Kimi".to_owned(),
        "codex" => "Codex".to_owned(),
        "grok" => "Grok".to_owned(),
        "grok-bot" | "grokbot" => "Grok Bot".to_owned(),
        "gemini" => "Gemini".to_owned(),
        "hermes" => "Hermes".to_owned(),
        "muse" => "Muse".to_owned(),
        "antigravity" => "Antigravity".to_owned(),
        "ollama" => "Ollama".to_owned(),
        "opencode" => "opencode".to_owned(),
        "pi" => "Pi".to_owned(),
        "cursor" => "Cursor".to_owned(),
        "aider" => "Aider".to_owned(),
        "copilot" => "Copilot".to_owned(),
        other => ui_string(other, 64),
    }
}

/// Format temperature in °C or `"—"` when absent (`InfoView.tempText`).
pub fn temp_text(c: Option<f64>) -> String {
    match c {
        Some(v) if v.is_finite() => format!("{:.0}°", v.round()),
        _ => "—".to_owned(),
    }
}

/// Temperature colour thresholds (`InfoView.tempTone` / UI_SPEC §2.2):
/// `>=90` red, `>=80` yellow, else green, `None` faint.
pub fn temp_tone(theme: &OmarchyTheme, c: Option<f64>) -> Rgba {
    match c {
        Some(v) if v.is_finite() => {
            if v >= 90.0 {
                theme.red
            } else if v >= 80.0 {
                theme.yellow
            } else {
                theme.green
            }
        }
        _ => theme.text_faint(),
    }
}

/// Collapse leading `/home/<user>` to `~` when privacy mode is enabled.
pub fn display_path(path: &str, privacy: bool) -> String {
    if !privacy {
        return path.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/home/") {
        if let Some(idx) = rest.find('/') {
            return format!("~{}", &rest[idx..]);
        }
        if !rest.is_empty() {
            return "~".to_owned();
        }
    }
    path.to_owned()
}

/// Mask every `/home/<user>` segment inside a command string under privacy mode.
pub fn mask_home_in_cmd(cmd: &str, privacy: bool) -> String {
    if !privacy {
        return cmd.to_owned();
    }
    let mut out = String::with_capacity(cmd.len());
    let mut rest = cmd;
    while let Some(pos) = rest.find("/home/") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 6..];
        let end = after.find(|c: char| c == '/' || c.is_whitespace()).unwrap_or(after.len());
        if end == 0 {
            out.push_str("/home/");
            rest = after;
        } else {
            out.push('~');
            rest = &after[end..];
        }
    }
    out.push_str(rest);
    out
}

/// Strip verbose vendor prefixes from GPU model strings.
pub fn short_gpu_name(name: &str, strip_rtx: bool) -> String {
    let mut s = name.replace("NVIDIA ", "").replace("GeForce ", "");
    if strip_rtx {
        s = s.replace("RTX ", "");
    } else {
        s = s.replace("Laptop GPU", "");
    }
    s.trim().to_owned()
}

/// Resolve all GPUs from `MachineStats`, falling back to legacy single `gpu`
/// when `gpus` is empty (e.g. demo snapshot or older collector).
pub fn resolved_gpus(m: &MachineStats) -> Vec<GpuRow> {
    if !m.gpus.is_empty() {
        return m.gpus.clone();
    }
    if let Some(g) = &m.gpu {
        return vec![GpuRow {
            index: 0,
            name: g.name.clone(),
            util: g.util,
            mem_used: g.mem_used,
            mem_total: g.mem_total,
            temp: g.temp,
            ..Default::default()
        }];
    }
    Vec::new()
}

// ---- shared mini widgets for charts -----------------------------------------

/// Meter with dynamic monospace elision + `Wrapping::None` so labels and
/// values NEVER wrap onto a second line in narrow 2-column grids (MACHINE,
/// UPSTAIRS, USAGE, NVTOP). Matches QML's single-line elide behaviour.
pub fn elided_meter<'a, M: 'a>(
    theme: &OmarchyTheme,
    label: &str,
    value: &str,
    fraction: f32,
    tone: Rgba,
    avail_width: f32,
) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let font_px = theme.font_px(font::BODY_SMALL);
    let gap = (spacing::SM * s).round();
    let char_w = font_px * crate::widgets::elide::ADVANCE_EM;
    let usable = (avail_width - 4.0).max(60.0);

    let natural_lbl_w = label.chars().count() as f32 * char_w;
    let natural_val_w = value.chars().count() as f32 * char_w;
    let (lbl_elided, val_elided) = if natural_lbl_w + gap + natural_val_w <= usable {
        (label.to_owned(), value.to_owned())
    } else {
        let lbl_cap = (usable * 0.36).max(44.0);
        let lbl_budget = natural_lbl_w.min(lbl_cap);
        let lbl = elide_right(label, lbl_budget, font_px);
        let actual_lbl_w = lbl.chars().count() as f32 * char_w;
        let val_budget = (usable - actual_lbl_w - gap).max(32.0);
        let val = elide_right(value, val_budget, font_px);
        (lbl, val)
    };

    let header = row![
        text(lbl_elided)
            .font(MONO)
            .size(font_px)
            .color(color(theme.text_dim()))
            .wrapping(Wrapping::None),
        space::horizontal(),
        text(val_elided)
            .font(MONO)
            .size(font_px)
            .color(color(theme.foreground))
            .wrapping(Wrapping::None),
    ]
    .spacing(gap)
    .width(Length::Fill);

    column![
        container(header).width(Length::Fill).clip(true),
        mini_bar(theme, fraction, tone, 0.10),
    ]
    .spacing(spacing::XS * s)
    .width(Length::Fill)
    .into()
}

/// 1 px horizontal divider (`fg@0.10`).
pub fn divider_h<'a, M: 'a>(theme: &OmarchyTheme) -> Element<'a, M> {
    let c = color(theme.foreground.alpha(0.10));
    container(space().height(1.0).width(Length::Fill))
        .width(Length::Fill)
        .style(move |_t| container::Style {
            background: Some(c.into()),
            ..Default::default()
        })
        .into()
}

/// 1 px vertical divider (`fg@0.10`).
pub fn divider_v<'a, M: 'a>(theme: &OmarchyTheme) -> Element<'a, M> {
    let c = color(theme.foreground.alpha(0.10));
    container(space().width(1.0).height(Length::Fill))
        .height(Length::Fill)
        .style(move |_t| container::Style {
            background: Some(c.into()),
            ..Default::default()
        })
        .into()
}

/// Compact rounded horizontal progress bar (`height = max(3, 4*fs)`).
pub fn mini_bar<'a, M: 'a>(theme: &OmarchyTheme, fraction: f32, tone: Rgba, track_alpha: f32) -> Element<'a, M> {
    let h = (4.0 * theme.font_scale).round().max(3.0);
    let f = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    let filled = (f * 1000.0).round() as u16;
    let track = color(theme.foreground.alpha(track_alpha));
    let fill = color(tone);
    let radius = h / 2.0;

    let inner: Element<'a, M> = if filled == 0 {
        space().width(Length::Fill).height(h).into()
    } else if filled >= 1000 {
        container(space().width(Length::Fill).height(h))
            .width(Length::Fill)
            .style(move |_t| container::Style {
                background: Some(fill.into()),
                border: Border { radius: radius.into(), ..Default::default() },
                ..Default::default()
            })
            .into()
    } else {
        let fill_part = container(space().height(h))
            .width(Length::FillPortion(filled))
            .style(move |_t| container::Style {
                background: Some(fill.into()),
                border: Border { radius: radius.into(), ..Default::default() },
                ..Default::default()
            });
        row![fill_part, space().width(Length::FillPortion(1000 - filled)).height(h)].into()
    };

    container(inner)
        .width(Length::Fill)
        .height(Length::Fixed(h))
        .style(move |_t| container::Style {
            background: Some(track.into()),
            border: Border { radius: radius.into(), ..Default::default() },
            ..Default::default()
        })
        .into()
}

/// Styled tag supporting optional fixed width, opacity scaling (e.g. 0.35
/// dimmed chips), and optional click handler.
pub fn chip_tag<'a, M: Clone + 'a>(
    theme: &OmarchyTheme,
    label: &str,
    tone: Rgba,
    opacity: f32,
    fixed_width: Option<f32>,
    on_click: Option<M>,
) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let alpha = opacity.clamp(0.0, 1.0);
    let fill = color(tone.alpha(0.18 * alpha));
    let edge = color(tone.alpha(0.50 * alpha));
    let txt_col = color(tone.alpha(tone.a * alpha));
    let radius = theme.radius;
    let font_px = theme.font_px(font::CAPTION);
    let display = match fixed_width {
        Some(w) => elide_right(label, (w - spacing::MD * s * 2.0).max(8.0), font_px),
        None => label.to_owned(),
    };
    let mut box_c = container(
        text(display)
            .font(MONO_BOLD)
            .size(font_px)
            .color(txt_col),
    )
    .padding([spacing::XS * s, spacing::MD * s])
    .align_x(Alignment::Center)
    .align_y(Alignment::Center)
    .clip(true)
    .style(move |_t| container::Style {
        background: Some(fill.into()),
        border: Border { color: edge, width: 1.0, radius: radius.into() },
        ..Default::default()
    });
    if let Some(w) = fixed_width {
        box_c = box_c.width(Length::Fixed(w));
    }
    if let Some(msg) = on_click {
        mouse_area(box_c)
            .on_press(msg)
            .interaction(iced::mouse::Interaction::Pointer)
            .into()
    } else {
        box_c.into()
    }
}

/// Glass card with optional breathing outer glow border (UI_SPEC §3: 2 px in
/// `glow_tone`, opacity breathing 0.12..=0.42 on a 2400 ms sine cycle).
pub fn glow_card<'a, M: 'a>(
    ctx: &ViewCtx<'_>,
    title: &str,
    hint: &str,
    glow: Option<Rgba>,
    body: Element<'a, M>,
) -> Element<'a, M> {
    let inner = card(ctx.theme, title, hint, body);
    let Some(tone) = glow else {
        return inner;
    };
    let phase = (ctx.anim.elapsed().as_secs_f32() * std::f32::consts::TAU / 2.4).sin();
    let alpha = 0.27 + 0.15 * phase; // 0.12 ..= 0.42
    let edge = color(tone.alpha(alpha));
    let radius = ctx.theme.radius + 2.0;
    container(inner)
        .width(Length::Fill)
        .style(move |_t| container::Style {
            border: Border { color: edge, width: 2.0, radius: radius.into() },
            ..Default::default()
        })
        .into()
}

/// Custom thin scrollbar matching UI_SPEC §8 (`fg@0.09` rail, `cyan@0.55/0.78/1.0` scroller).
pub fn scroll_style(theme: &OmarchyTheme) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
    let rail_hover = color(theme.foreground.alpha(0.09));
    let scroller_base = color(theme.cyan.alpha(0.55));
    let scroller_hover = color(theme.cyan.alpha(0.78));
    let scroller_drag = color(theme.cyan);
    let radius = 4.0_f32;
    let icon = color(theme.foreground);
    move |_t, status| {
        let (rail_bg, scroller_col) = match status {
            scrollable::Status::Active { .. } => (None, scroller_base),
            scrollable::Status::Hovered { is_vertical_scrollbar_hovered: true, .. } => {
                (Some(rail_hover.into()), scroller_hover)
            }
            scrollable::Status::Hovered { .. } => (None, scroller_base),
            scrollable::Status::Dragged { is_vertical_scrollbar_dragged: true, .. } => {
                (Some(rail_hover.into()), scroller_drag)
            }
            scrollable::Status::Dragged { .. } => (None, scroller_hover),
        };
        let rail = scrollable::Rail {
            background: rail_bg,
            border: Border { radius: radius.into(), ..Default::default() },
            scroller: scrollable::Scroller {
                background: scroller_col.into(),
                border: Border { radius: radius.into(), ..Default::default() },
            },
        };
        scrollable::Style {
            container: container::Style::default(),
            vertical_rail: rail,
            horizontal_rail: rail,
            gap: None,
            auto_scroll: scrollable::AutoScroll {
                background: Color::TRANSPARENT.into(),
                border: Border::default(),
                shadow: Shadow::default(),
                icon,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_parity_with_qml() {
        assert_eq!(fmt_bytes(0), "0B");
        assert_eq!(fmt_bytes(512), "512B");
        assert_eq!(fmt_bytes(283 * 1024 * 1024), "283M");
        assert_eq!(fmt_bytes(61 * 1024 * 1024), "61.0M");
        assert_eq!(fmt_bytes(1_503_238_553), "1.4G");
        assert_eq!(fmt_bytes(8 * 1024 * 1024 * 1024), "8.0G");

        assert_eq!(fmt_rate(550_000.0), "4.4Mb/s");
        assert_eq!(fmt_rate(39_625.0), "317Kb/s");
        assert_eq!(fmt_rate(f64::NAN), "—");

        assert_eq!(fmt_dur(2.0 * 86_400.0 + 19.0 * 3_600.0 + 120.0), "2d 19h");
        assert_eq!(fmt_dur(35.0 * 60.0), "35m");
        assert_eq!(fmt_dur(5_400.0), "1h 30m");

        assert_eq!(fmt_until(1000, 1000), "now");
        assert_eq!(fmt_until(16 * 3_600_000 + 21 * 60_000, 0), "16h 21m");
        assert_eq!(fmt_until(6 * 86_400_000 + 16 * 3_600_000, 0), "6d 16h");

        assert_eq!(fmt_tokens(12.5e9), "12.5B");
        assert_eq!(fmt_tokens(37.4e6), "37.4M");
        assert_eq!(fmt_tokens(184_000.0), "184K");
        assert_eq!(fmt_tokens(42.0), "42");

        assert_eq!(fmt_money(0.4), "$0.40");
        assert_eq!(fmt_money(140.2), "$140");
        assert_eq!(fmt_money(1_250.0), "$1.2k");

        assert_eq!(provider_label("claude"), "Claude");
        assert_eq!(provider_label("opencode"), "opencode");
        assert_eq!(provider_label("agy"), "agy");
        assert_eq!(provider_label("local"), "local");

        assert_eq!(display_path("/home/nathan/quant", true), "~/quant");
        assert_eq!(display_path("/home/nathan", true), "~");
        assert_eq!(display_path("/home/nathan/quant", false), "/home/nathan/quant");
        assert_eq!(
            mask_home_in_cmd("python /home/nathan/a.py --out /home/bob/b", true),
            "python ~/a.py --out ~/b"
        );
    }

    #[test]
    fn all_chart_views_render_cleanly_on_demo_snapshot() {
        let raw = include_str!("../../../infomarchy-core/tests/fixtures/demo-snapshot.json");
        let snap = infomarchy_core::Snapshot::from_json(raw).expect("parse demo snapshot");
        let settings = infomarchy_core::DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let mut state = State::default();

        for width in [1900.0_f32, 1000.0, 600.0] {
            for privacy in [false, true] {
                let ctx = ViewCtx {
                    snapshot: &snap,
                    settings: &settings,
                    theme: &theme,
                    privacy,
                    keyboard_available: true,
                    now_ms: snap.ts,
                    anim: std::time::Instant::now(),
                    width,
                    project_filter: None,
                    selected_pid: None,
                };
                let _ = view_processes(&state, ctx);
                let _ = view_usage(&state, ViewCtx { width: 520.0_f32.min(width), ..ctx });
                let _ = view_heatmap(&state, heatmap::Which::Activity, ctx);
                let _ = view_heatmap(&state, heatmap::Which::Github, ctx);
                let _ = view_heatmap(&state, heatmap::Which::Gitea, ctx);
                let _ = view_machine(ViewCtx { width: 520.0_f32.min(width), ..ctx });
                let _ = view_upstairs(ViewCtx { width: 520.0_f32.min(width), ..ctx });
                let _ = view_changes_state(&state, ctx);
                let _ = view_projects(ctx);
                let _ = view_local_ai(&state, ViewCtx { width: 520.0_f32.min(width), ..ctx });
            }
        }

        // State clear_heat_filters clears all 3 heatmaps cleanly.
        state.activity.selected_cell = Some(10);
        state.github.selected_series = Some("commit".into());
        state.gitea.selected_cell = Some(5);
        state.clear_heat_filters();
        assert_eq!(state.activity_filter(), (None, None));
        assert_eq!(state.github.selected_series, None);
        assert_eq!(state.gitea.selected_cell, None);
    }

    #[test]
    fn multi_size_cache_keys_distinct_monitors_and_bounds_entries() {
        let cache = MultiSizeCache::new();
        assert!(cache.is_empty());
        // DP-1, DP-2, DP-3 distinct sizes
        cache.insert_key_for_test(620, 91);
        cache.insert_key_for_test(460, 91);
        cache.insert_key_for_test(240, 91);
        assert_eq!(cache.len(), 3);
        // Re-hitting an existing size doesn't grow
        cache.insert_key_for_test(620, 91);
        assert_eq!(cache.len(), 3);
        // Bounded to MAX_SIZE_CACHES even under continuous resizes
        for w in 100..120 {
            cache.insert_key_for_test(w, 91);
        }
        assert_eq!(cache.len(), MAX_SIZE_CACHES);
        cache.clear();
    }
}
