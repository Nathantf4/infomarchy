//! Shared 7×24 HeatPanel (UI_SPEC §5.5) for ACTIVITY, GITHUB, and GITEA ·
//! LAST 7 DAYS on `iced::widget::canvas` + `canvas::Cache`:
//! - Crisp 1 px inset cells, `fg@0.05` empty base, dominant series colour with
//!   volume-scaled alpha (`0.25 + 0.75 * n / max`)
//! - Day labels (`Su`..`Sa`) from actual local-midnight timestamps
//! - 1 px vertical red "now" tick spanning today's row
//! - Interactive hover breakdown tooltip & hover outline
//! - Click-to-filter (Activity) / click-to-pin (GitHub & Gitea)
//! - Clickable legend kind filter chips + right-aligned status / `clear`
//! - Graceful empty/unconfigured/stale/backfilling status strings

use std::collections::BTreeMap;

use chrono::{Datelike, Local, TimeZone, Timelike};
use iced::alignment::{Horizontal, Vertical};
use iced::mouse;
use iced::widget::canvas::{self, Action, Event, Geometry, Path, Stroke, Text};
use iced::widget::text::Wrapping;
use iced::widget::{canvas as canvas_widget, column, container, mouse_area, row, space, text, Row};
use iced::{Alignment, Border, Color, Element, Length, Pixels, Point, Rectangle, Renderer, Size, Theme};
use infomarchy_core::heatmap::{ForgeHeatmap, HEATMAP_DAYS, HEATMAP_HOURS};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::OmarchyTheme;

use crate::charts::{provider_label, MultiSizeCache};
use crate::common::{color, Effect, ViewCtx};
use crate::widgets::{card, elide_right, MONO};

pub const ACTIVITY_KINDS: &[&str] = &[
    "claude", "codex", "grok", "hermes", "opencode", "pi", "cursor", "gemini", "ollama",
];
pub const GITHUB_KINDS: &[&str] = &["commit", "pr", "review", "issue", "comment", "other"];
pub const GITEA_KINDS: &[&str] = &["push", "pr", "review", "issue", "comment", "other"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Which {
    Activity,
    Github,
    Gitea,
}

#[derive(Debug, Default)]
pub struct HeatUi {
    pub cache: MultiSizeCache,
    pub hovered: Option<usize>,
    pub selected_cell: Option<usize>,
    pub selected_series: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Hover(Option<usize>),
    Select(Option<usize>),
    Series(Option<String>),
    Clear,
}

pub fn update(ui: &mut HeatUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let _ = ctx;
    match msg {
        Msg::Hover(c) => {
            if ui.hovered != c {
                ui.hovered = c;
                ui.cache.clear();
            }
        }
        Msg::Select(c) => {
            ui.selected_cell = if ui.selected_cell == c { None } else { c };
            ui.cache.clear();
        }
        Msg::Series(s) => {
            ui.selected_series = if ui.selected_series == s { None } else { s };
            ui.cache.clear();
        }
        Msg::Clear => {
            ui.selected_cell = None;
            ui.selected_series = None;
            ui.cache.clear();
        }
    }
    Effect::None
}

/// Pure coordinate hit-test for the 7×24 grid (accounting for the `34*fs` day-label gutter).
pub fn hit_test_cell(pos: Point, bounds: Size, font_scale: f32) -> Option<usize> {
    let label_w = (34.0 * font_scale).round();
    if pos.x < label_w || pos.x >= bounds.width || pos.y < 0.0 || pos.y >= bounds.height {
        return None;
    }
    let cw = (bounds.width - label_w) / HEATMAP_HOURS as f32;
    let ch = bounds.height / HEATMAP_DAYS as f32;
    if cw <= 0.0 || ch <= 0.0 {
        return None;
    }
    let h = ((pos.x - label_w) / cw).floor() as isize;
    let d = (pos.y / ch).floor() as isize;
    if (0..HEATMAP_HOURS as isize).contains(&h) && (0..HEATMAP_DAYS as isize).contains(&d) {
        Some(d as usize * HEATMAP_HOURS + h as usize)
    } else {
        None
    }
}

pub fn kind_color(which: Which, theme: &OmarchyTheme, kind: &str) -> Rgba {
    match which {
        Which::Activity => theme.provider_color(kind),
        Which::Github | Which::Gitea => match kind {
            "commit" | "push" => theme.green,
            "pr" => theme.magenta,
            "review" => theme.cyan,
            "issue" => theme.yellow,
            "comment" => theme.blue,
            _ => theme.text_dim(),
        },
    }
}

pub fn kind_label(which: Which, kind: &str) -> String {
    match which {
        Which::Activity => provider_label(kind),
        Which::Github => match kind {
            "commit" => "commits".into(),
            "pr" => "PRs".into(),
            "review" => "reviews".into(),
            "issue" => "issues".into(),
            "comment" => "comments".into(),
            "other" => "other".into(),
            other => other.to_owned(),
        },
        Which::Gitea => match kind {
            "push" => "pushes".into(),
            "pr" => "PRs".into(),
            "review" => "reviews".into(),
            "issue" => "issues".into(),
            "comment" => "comments".into(),
            "other" => "other".into(),
            other => other.to_owned(),
        },
    }
}

fn day_ts(days: &[i64], start_ts: i64, day: usize, now_ms: i64) -> i64 {
    if let Some(&ts) = days.get(day)
        && ts > 0
    {
        return ts;
    }
    if start_ts > 0 {
        return start_ts + day as i64 * 86_400_000;
    }
    now_ms - (HEATMAP_DAYS.saturating_sub(1 + day)) as i64 * 86_400_000
}

fn weekday_short(ts_ms: i64) -> &'static str {
    const NAMES: [&str; 7] = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
    Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| NAMES[dt.weekday().num_days_from_sunday() as usize])
        .unwrap_or("  ")
}

fn format_day_hour(ts_ms: i64, hour: usize) -> String {
    let date_part = Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| dt.format("%a %-d %b").to_string())
        .unwrap_or_default();
    format!("{date_part} {hour:02}:00")
}

/// Normalized per-cell data used by the shared canvas renderer.
#[derive(Clone)]
struct CellData {
    total: u32,
    by_kind: BTreeMap<String, u32>,
    by_repo: BTreeMap<String, u32>,
}

impl CellData {
    fn filtered_count(&self, selected_kind: Option<&str>) -> u32 {
        match selected_kind {
            Some(k) => self.by_kind.get(k).copied().unwrap_or(0),
            None => self.total,
        }
    }

    fn dominant_kind<'a>(&'a self, selected_kind: Option<&'a str>) -> Option<&'a str> {
        if let Some(k) = selected_kind {
            return Some(k);
        }
        self.by_kind
            .iter()
            .max_by_key(|(_, v)| **v)
            .map(|(k, _)| k.as_str())
    }
}

fn format_cell_label(
    which: Which,
    cells: &[CellData],
    days: &[i64],
    start_ts: i64,
    now_ms: i64,
    index: usize,
) -> String {
    let d = index / HEATMAP_HOURS;
    let h = index % HEATMAP_HOURS;
    let ts = day_ts(days, start_ts, d, now_ms);
    let unit = match which {
        Which::Activity => "prompts",
        Which::Github | Which::Gitea => "events",
    };
    let Some(c) = cells.get(index) else {
        return format!("{} · 0 {unit}", format_day_hour(ts, h));
    };
    let mut parts: Vec<String> = c
        .by_kind
        .iter()
        .filter(|(_, v)| **v > 0)
        .map(|(k, v)| format!("{} {v}", kind_label(which, k)))
        .collect();
    let mut label = format!("{} · {} {unit}", format_day_hour(ts, h), c.total);
    if !parts.is_empty() {
        label.push_str(" · ");
        label.push_str(&parts.join(" · "));
    }
    if matches!(which, Which::Github | Which::Gitea) && !c.by_repo.is_empty() {
        let mut repos: Vec<(&String, &u32)> = c.by_repo.iter().collect();
        repos.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        parts.clear();
        for (r, _) in repos.iter().take(3) {
            let short = r.split_once('/').map_or(r.as_str(), |(_, tail)| tail);
            parts.push(short.to_owned());
        }
        if !parts.is_empty() {
            label.push_str(" · ");
            label.push_str(&parts.join(", "));
            if repos.len() > 3 {
                label.push_str(&format!(" +{}", repos.len() - 3));
            }
        }
    }
    label
}

/// Forge status line (`InfoView.githubStatus` / `InfoView.giteaStatus`).
pub fn forge_status(which: Which, forge: &ForgeHeatmap, privacy: bool) -> String {
    let is_gitea = which == Which::Gitea;
    match forge.state.as_str() {
        "missing" => {
            if is_gitea {
                "Gitea not configured · run tea login add".into()
            } else {
                "gh not installed · pacman -S github-cli".into()
            }
        }
        "unauthenticated" => {
            if is_gitea {
                "Gitea not authenticated · check tea login".into()
            } else {
                "gh not authenticated · run gh auth login".into()
            }
        }
        "configuration" if is_gitea => {
            if forge.error.is_empty() {
                "check tea login".into()
            } else {
                forge.error.clone()
            }
        }
        "disabled" if is_gitea => "Gitea fetching disabled".into(),
        "pending" | "loading" => {
            if is_gitea {
                "fetching Gitea activity…".into()
            } else {
                "fetching GitHub activity…".into()
            }
        }
        "unavailable" | "error" => {
            let err = if forge.error.is_empty() {
                "fetch failed"
            } else {
                forge.error.as_str()
            };
            if is_gitea {
                format!("Gitea unreachable · {err}")
            } else {
                format!("GitHub unreachable · {err}")
            }
        }
        "stale" => {
            let err = if forge.error.is_empty() {
                "fetch failed"
            } else {
                forge.error.as_str()
            };
            format!("stale · {err} · cached rows")
        }
        "ok" => {
            let login_prefix = if privacy || forge.login.is_empty() {
                String::new()
            } else {
                format!("@{} · ", forge.login)
            };
            let partial = if forge.coverage == "partial" {
                "filling older days · "
            } else {
                ""
            };
            format!("{login_prefix}{partial}hover · click pins · red = now")
        }
        _ => String::new(),
    }
}

pub fn forge_hint(which: Which, forge: &ForgeHeatmap, privacy: bool) -> String {
    let kinds = match which {
        Which::Github => GITHUB_KINDS,
        Which::Gitea => GITEA_KINDS,
        Which::Activity => return String::new(),
    };
    let mut parts = Vec::new();
    for k in kinds {
        if let Some(wc) = forge.counts.get(*k) {
            let today = wc.today.unwrap_or(0);
            if wc.week > 0 || today > 0 {
                parts.push(format!("{} {today}/{}", kind_label(which, k), wc.week));
            }
        }
    }
    if parts.is_empty() {
        if privacy || forge.login.is_empty() {
            String::new()
        } else {
            format!("@{}", forge.login)
        }
    } else {
        format!("today/week · {}", parts.join(" · "))
    }
}

struct HeatGrid<'a> {
    cache: &'a MultiSizeCache,
    which: Which,
    theme: OmarchyTheme,
    cells: Vec<CellData>,
    days: Vec<i64>,
    start_ts: i64,
    now_ms: i64,
    hovered: Option<usize>,
    selected_cell: Option<usize>,
    selected_series: Option<String>,
    empty_text: String,
    tooltip_text: String,
    fs: f32,
    cap_px: f32,
}

impl canvas::Program<Msg> for HeatGrid<'_> {
    type State = ();

    fn update(
        &self,
        _state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Msg>> {
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let hit = cursor
                    .position_in(bounds)
                    .and_then(|p| hit_test_cell(p, bounds.size(), self.fs));
                if hit != self.hovered {
                    return Some(Action::publish(Msg::Hover(hit)));
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) if self.hovered.is_some() => {
                return Some(Action::publish(Msg::Hover(None)));
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(hit) = cursor
                    .position_in(bounds)
                    .and_then(|p| hit_test_cell(p, bounds.size(), self.fs))
                {
                    return Some(Action::publish(Msg::Select(Some(hit))).and_capture());
                }
            }
            _ => {}
        }
        None
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if cursor
            .position_in(bounds)
            .and_then(|p| hit_test_cell(p, bounds.size(), self.fs))
            .is_some()
        {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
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
            let label_w = (34.0 * self.fs).round();
            if bounds.width <= label_w + 10.0 || bounds.height <= 7.0 {
                return;
            }
            let cw = (bounds.width - label_w) / HEATMAP_HOURS as f32;
            let ch = bounds.height / HEATMAP_DAYS as f32;

            let sel_series = self.selected_series.as_deref();
            let max_n = self
                .cells
                .iter()
                .map(|c| c.filtered_count(sel_series))
                .max()
                .unwrap_or(0)
                .max(1);
            let has_any = self.cells.iter().any(|c| c.total > 0);

            let base_col = color(self.theme.heat_cell_base());
            let fg_col = color(self.theme.foreground);
            let faint_col = color(self.theme.text_faint());

            for d in 0..HEATMAP_DAYS {
                let ts = day_ts(&self.days, self.start_ts, d, self.now_ms);
                frame.fill_text(Text {
                    content: weekday_short(ts).to_owned(),
                    position: Point::new(0.0, d as f32 * ch + ch / 2.0),
                    color: faint_col,
                    size: Pixels(self.cap_px),
                    font: MONO,
                    align_y: Vertical::Center,
                    ..Text::default()
                });

                for h in 0..HEATMAP_HOURS {
                    let idx = d * HEATMAP_HOURS + h;
                    let x = label_w + h as f32 * cw;
                    let y = d as f32 * ch;
                    let rect_pt = Point::new(x + 1.0, y + 1.0);
                    let rect_sz = Size::new((cw - 2.0).max(1.0), (ch - 2.0).max(1.0));

                    frame.fill_rectangle(rect_pt, rect_sz, base_col);

                    if let Some(cell) = self.cells.get(idx) {
                        let n = cell.filtered_count(sel_series);
                        if n > 0 {
                            let dom = cell.dominant_kind(sel_series).unwrap_or("");
                            let tone = kind_color(self.which, &self.theme, dom);
                            let alpha = 0.25 + 0.75 * (n as f32 / max_n as f32).min(1.0);
                            frame.fill_rectangle(rect_pt, rect_sz, color(tone.alpha(alpha)));
                        }
                    }

                    if self.selected_cell == Some(idx) {
                        let sel_col = sel_series
                            .map(|k| color(kind_color(self.which, &self.theme, k)))
                            .unwrap_or(fg_col);
                        let p = Path::rectangle(rect_pt, rect_sz);
                        frame.stroke(&p, Stroke::default().with_color(sel_col).with_width(2.0));
                    } else if self.hovered == Some(idx) {
                        let p = Path::rectangle(
                            Point::new(x + 0.5, y + 0.5),
                            Size::new((cw - 1.0).max(1.0), (ch - 1.0).max(1.0)),
                        );
                        frame.stroke(
                            &p,
                            Stroke::default()
                                .with_color(Color { a: 0.9, ..fg_col })
                                .with_width(1.0),
                        );
                    }
                }
            }

            // Red "now" vertical tick on today's row
            if let Some(now_dt) = Local.timestamp_millis_opt(self.now_ms).single() {
                let today_row = (0..HEATMAP_DAYS).find(|&d| {
                    let ts = day_ts(&self.days, self.start_ts, d, self.now_ms);
                    Local.timestamp_millis_opt(ts).single().is_some_and(|dt| {
                        dt.year() == now_dt.year()
                            && dt.month() == now_dt.month()
                            && dt.day() == now_dt.day()
                    })
                });
                if let Some(nd) = today_row {
                    let frac_h = now_dt.hour() as f32 + now_dt.minute() as f32 / 60.0;
                    let nx = label_w + frac_h * cw;
                    let tick = Path::line(
                        Point::new(nx, nd as f32 * ch),
                        Point::new(nx, (nd + 1) as f32 * ch),
                    );
                    frame.stroke(
                        &tick,
                        Stroke::default()
                            .with_color(color(self.theme.red.alpha(0.8)))
                            .with_width(1.0),
                    );
                }
            }

            // Empty overlay text (e.g. Gitea not configured)
            if !has_any && !self.empty_text.is_empty() {
                frame.fill_text(Text {
                    content: self.empty_text.clone(),
                    position: Point::new(bounds.width / 2.0, bounds.height / 2.0),
                    color: faint_col,
                    size: Pixels(self.cap_px),
                    font: MONO,
                    align_x: Horizontal::Center.into(),
                    align_y: Vertical::Center,
                    ..Text::default()
                });
            }

            // Hover tooltip anchored cleanly next to the hovered cell
            if let Some(idx) = self.hovered
                && !self.tooltip_text.is_empty()
            {
                let d = idx / HEATMAP_HOURS;
                let h = idx % HEATMAP_HOURS;
                let pad_x = (spacing::LG * self.fs).round();
                let pad_y = (spacing::MD * self.fs).round();
                let max_tip_w = (bounds.width - pad_x * 2.0).max(40.0);
                let txt = elide_right(&self.tooltip_text, max_tip_w - pad_x * 2.0, self.cap_px);
                let text_w = txt.chars().count() as f32 * self.cap_px * crate::widgets::elide::ADVANCE_EM;
                let tip_w = (text_w + pad_x * 2.0).min(max_tip_w);
                let tip_h = self.cap_px + pad_y * 2.0;
                let raw_x = label_w + (h as f32 + 1.0) * cw + 6.0;
                let raw_y = d as f32 * ch - tip_h - 4.0;
                let tx = raw_x.clamp(0.0, (bounds.width - tip_w).max(0.0));
                let ty = if raw_y >= 0.0 {
                    raw_y
                } else {
                    ((d + 1) as f32 * ch + 4.0).clamp(0.0, (bounds.height - tip_h).max(0.0))
                };
                let tip_pos = Point::new(tx, ty);
                let tip_sz = Size::new(tip_w, tip_h);
                frame.fill_rectangle(tip_pos, tip_sz, color(self.theme.tooltip_bg()));
                let border = Path::rectangle(tip_pos, tip_sz);
                frame.stroke(
                    &border,
                    Stroke::default()
                        .with_color(color(self.theme.foreground.alpha(0.55)))
                        .with_width(1.0),
                );
                frame.fill_text(Text {
                    content: txt,
                    position: Point::new(tx + pad_x, ty + tip_h / 2.0),
                    color: fg_col,
                    size: Pixels(self.cap_px),
                    font: MONO,
                    align_y: Vertical::Center,
                    ..Text::default()
                });
            }
        });
        vec![geo]
    }
}

pub fn view<'a>(ui: &'a HeatUi, which: Which, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let t = ctx.theme;
    let fs = t.font_scale;
    let cap_px = ctx.px(font::CAPTION);
    let sp_xs = ctx.sp(spacing::XS);
    let sp_md = ctx.sp(spacing::MD);

    let (title, hint, kinds, cells, days, start_ts, idle_status, hover_status, empty_text) =
        match which {
            Which::Activity => {
                let hm = &ctx.snapshot.ai.heatmap;
                let mut hparts = Vec::new();
                for (k, c) in &ctx.snapshot.ai.counts {
                    hparts.push(format!("{} {}/{}", provider_label(k), c.today, c.week));
                }
                let hint = if hparts.is_empty() {
                    String::new()
                } else {
                    format!("today/week · {}", hparts.join(" · "))
                };
                let cells: Vec<CellData> = hm
                    .cells
                    .iter()
                    .map(|c| CellData {
                        total: c.total,
                        by_kind: c.by_provider.clone(),
                        by_repo: BTreeMap::new(),
                    })
                    .collect();
                (
                    "ACTIVITY · LAST 7 DAYS",
                    hint,
                    ACTIVITY_KINDS,
                    cells,
                    hm.days.clone(),
                    hm.start,
                    "hover · click filters tasks · red = now".to_owned(),
                    "click to filter tasks".to_owned(),
                    String::new(),
                )
            }
            Which::Github => {
                let gh = &ctx.snapshot.ai.github;
                let status = forge_status(Which::Github, gh, ctx.privacy);
                let empty = if gh.state == "ok" {
                    "no GitHub activity in the last 7 days".to_owned()
                } else {
                    status.clone()
                };
                let cells: Vec<CellData> = gh
                    .cells
                    .iter()
                    .map(|c| CellData {
                        total: c.total,
                        by_kind: c.by_kind.clone(),
                        by_repo: c.by_repo.clone(),
                    })
                    .collect();
                (
                    "GITHUB · LAST 7 DAYS",
                    forge_hint(Which::Github, gh, ctx.privacy),
                    GITHUB_KINDS,
                    cells,
                    gh.days.clone(),
                    gh.days.first().copied().unwrap_or(0),
                    status,
                    "click to pin".to_owned(),
                    empty,
                )
            }
            Which::Gitea => {
                let gt = &ctx.snapshot.ai.gitea;
                let status = forge_status(Which::Gitea, gt, ctx.privacy);
                let empty = if gt.state == "ok" {
                    "no Gitea activity in the last 7 days".to_owned()
                } else {
                    status.clone()
                };
                let cells: Vec<CellData> = gt
                    .cells
                    .iter()
                    .map(|c| CellData {
                        total: c.total,
                        by_kind: c.by_kind.clone(),
                        by_repo: c.by_repo.clone(),
                    })
                    .collect();
                (
                    "GITEA · LAST 7 DAYS",
                    forge_hint(Which::Gitea, gt, ctx.privacy),
                    GITEA_KINDS,
                    cells,
                    gt.days.clone(),
                    gt.days.first().copied().unwrap_or(0),
                    status,
                    "click to pin".to_owned(),
                    empty,
                )
            }
        };

    let tooltip_text = ui
        .hovered
        .map(|idx| format_cell_label(which, &cells, &days, start_ts, ctx.now_ms, idx))
        .unwrap_or_default();

    let filter_active = ui.selected_cell.is_some() || ui.selected_series.is_some();
    let status_text = if ui.hovered.is_some() {
        hover_status
    } else if !filter_active {
        idle_status
    } else if matches!(which, Which::Github | Which::Gitea)
        && let Some(idx) = ui.selected_cell
    {
        let full = format_cell_label(which, &cells, &days, start_ts, ctx.now_ms, idx);
        match ui.selected_series.as_deref() {
            Some(k) => format!("pinned · {full} · {} · clear", kind_label(which, k)),
            None => format!("pinned · {full} · clear"),
        }
    } else {
        let mut fparts = Vec::new();
        if let Some(idx) = ui.selected_cell {
            let d = idx / HEATMAP_HOURS;
            let h = idx % HEATMAP_HOURS;
            let ts = day_ts(&days, start_ts, d, ctx.now_ms);
            fparts.push(format_day_hour(ts, h));
        }
        if let Some(k) = ui.selected_series.as_deref() {
            fparts.push(kind_label(which, k));
        }
        format!("filtered · {} · clear", fparts.join(" · "))
    };

    let grid = HeatGrid {
        cache: &ui.cache,
        which,
        theme: t.clone(),
        cells,
        days,
        start_ts,
        now_ms: ctx.now_ms,
        hovered: ui.hovered,
        selected_cell: ui.selected_cell,
        selected_series: ui.selected_series.clone(),
        empty_text,
        tooltip_text,
        fs,
        cap_px,
    };

    // Legend row: single compact line matching GITHUB/GITEA height (golden screenshot).
    let card_inner_w = (ctx.width - ctx.sp(spacing::XL) * 2.0).max(160.0);
    let char_w = cap_px * crate::widgets::elide::ADVANCE_EM;
    let chip_pad_x = (spacing::XXS * fs).max(2.0);
    let chip_pad_y = (spacing::XXS * fs).max(1.0);
    let chip_gap = (spacing::SM * fs).max(3.0);
    let swatch_sz = (7.0 * fs).round().max(6.0);

    let mut legend_chips: Vec<Element<'a, Msg>> = Vec::new();
    let mut chips_total_w = 0.0_f32;
    for (idx, &k) in kinds.iter().enumerate() {
        let lbl = kind_label(which, k);
        let selected = ui.selected_series.as_deref() == Some(k);
        let dimmed = ui.selected_series.is_some() && !selected;
        let alpha = if dimmed { 0.34 } else { 1.0 };
        let tone = kind_color(which, t, k);
        let sw_col = color(tone.alpha(tone.a * alpha));
        let lbl_col = color(t.text_faint().alpha(t.text_faint().a * alpha));
        let bg = selected.then(|| color(tone.alpha(0.16)));
        let edge = if selected {
            color(tone.alpha(0.8))
        } else {
            Color::TRANSPARENT
        };
        let radius = t.radius;

        let chip_w = swatch_sz + sp_xs + lbl.chars().count() as f32 * char_w + chip_pad_x * 2.0;
        if idx > 0 {
            chips_total_w += chip_gap;
        }
        chips_total_w += chip_w;

        let swatch = container(space().width(swatch_sz).height(swatch_sz)).style(move |_t| {
            container::Style {
                background: Some(sw_col.into()),
                border: Border { radius: 2.0.into(), ..Default::default() },
                ..Default::default()
            }
        });
        let chip = container(
            row![
                swatch,
                text(lbl)
                    .font(MONO)
                    .size(cap_px)
                    .color(lbl_col)
                    .wrapping(Wrapping::None),
            ]
            .spacing(sp_xs)
            .align_y(Alignment::Center),
        )
        .padding([chip_pad_y, chip_pad_x])
        .style(move |_t| container::Style {
            background: bg.map(Into::into),
            border: Border {
                color: edge,
                width: if selected { 1.0 } else { 0.0 },
                radius: radius.into(),
            },
            ..Default::default()
        });

        legend_chips.push(
            mouse_area(chip)
                .on_press(Msg::Series(Some(k.to_owned())))
                .interaction(mouse::Interaction::Pointer)
                .into(),
        );
    }

    let status_avail = (card_inner_w - chips_total_w - sp_md - 4.0).max(0.0);
    let mut legend_row = Row::with_children(legend_chips)
        .spacing(chip_gap)
        .align_y(Alignment::Center);
    if status_avail >= 36.0 {
        let status_el: Element<'a, Msg> = {
            let txt = text(elide_right(&status_text, status_avail, cap_px))
                .font(MONO)
                .size(cap_px)
                .color(color(t.text_dim()))
                .align_x(Horizontal::Right)
                .wrapping(Wrapping::None);
            if filter_active && ui.hovered.is_none() {
                mouse_area(txt)
                    .on_press(Msg::Clear)
                    .interaction(mouse::Interaction::Pointer)
                    .into()
            } else {
                txt.into()
            }
        };
        legend_row = legend_row.push(space::horizontal()).push(status_el);
    }
    let legend_bar = container(legend_row.width(Length::Fill))
        .width(Length::Fill)
        .clip(true);

    let body = column![
        canvas_widget(grid)
            .width(Length::Fill)
            .height(Length::Fixed((7.0 * 13.0 * fs).round())),
        legend_bar,
    ]
    .spacing(sp_md)
    .width(Length::Fill);

    card(t, title, &hint, body.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::heatmap::WeekCount;

    #[test]
    fn heatmap_coordinate_hit_testing() {
        let sz = Size::new(514.0, 91.0); // label_w=34, grid_w=480 -> cw=20, ch=13
        // Inside day-label gutter -> None
        assert_eq!(hit_test_cell(Point::new(10.0, 10.0), sz, 1.0), None);
        assert_eq!(hit_test_cell(Point::new(33.9, 10.0), sz, 1.0), None);
        // Top-left cell (day 0, hour 0)
        assert_eq!(hit_test_cell(Point::new(34.0, 0.0), sz, 1.0), Some(0));
        assert_eq!(hit_test_cell(Point::new(53.9, 12.9), sz, 1.0), Some(0));
        // Day 0, hour 1
        assert_eq!(hit_test_cell(Point::new(54.0, 5.0), sz, 1.0), Some(1));
        // Day 6, hour 23 (bottom-right cell = 167)
        assert_eq!(hit_test_cell(Point::new(513.0, 90.0), sz, 1.0), Some(167));
        // Out of bounds -> None
        assert_eq!(hit_test_cell(Point::new(514.0, 50.0), sz, 1.0), None);
        assert_eq!(hit_test_cell(Point::new(100.0, 91.0), sz, 1.0), None);
        assert_eq!(hit_test_cell(Point::new(100.0, -1.0), sz, 1.0), None);
    }

    #[test]
    fn forge_status_and_privacy_masking() {
        let mut gitea = ForgeHeatmap {
            state: "missing".into(),
            ..Default::default()
        };
        assert_eq!(
            forge_status(Which::Gitea, &gitea, false),
            "Gitea not configured · run tea login add"
        );
        gitea.state = "stale".into();
        gitea.error = "timeout".into();
        assert_eq!(
            forge_status(Which::Gitea, &gitea, false),
            "stale · timeout · cached rows"
        );

        let gh = ForgeHeatmap {
            state: "ok".into(),
            login: "NathanTf4".into(),
            coverage: "partial".into(),
            ..Default::default()
        };
        assert!(forge_status(Which::Github, &gh, false).starts_with("@NathanTf4 · filling older days"));
        assert!(!forge_status(Which::Github, &gh, true).contains("NathanTf4"));
        assert_eq!(forge_hint(Which::Github, &gh, false), "@NathanTf4");
        assert_eq!(forge_hint(Which::Github, &gh, true), "");

        let mut gh_counts = gh;
        gh_counts.counts.insert("commit".into(), WeekCount { week: 119, today: Some(33) });
        assert_eq!(forge_hint(Which::Github, &gh_counts, false), "today/week · commits 33/119");
    }

    #[test]
    fn toggle_selection_and_clear() {
        let snap = infomarchy_core::Snapshot::default();
        let settings = infomarchy_core::DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let ctx = ViewCtx {
            snapshot: &snap,
            settings: &settings,
            theme: &theme,
            privacy: false,
            keyboard_available: false,
            now_ms: 0,
            anim: std::time::Instant::now(),
            width: 500.0,
            project_filter: None,
            selected_pid: None,
        };
        let mut ui = HeatUi::default();
        update(&mut ui, Msg::Select(Some(42)), &ctx);
        assert_eq!(ui.selected_cell, Some(42));
        update(&mut ui, Msg::Select(Some(42)), &ctx);
        assert_eq!(ui.selected_cell, None);
        update(&mut ui, Msg::Series(Some("claude".into())), &ctx);
        assert_eq!(ui.selected_series.as_deref(), Some("claude"));
        update(&mut ui, Msg::Clear, &ctx);
        assert_eq!(ui.selected_cell, None);
        assert_eq!(ui.selected_series, None);
    }
}
