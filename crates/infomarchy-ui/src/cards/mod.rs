//! # Cards — owned by the **ui-cards** worker.
//!
//! LIVE AI SESSIONS (session cards, quiet grouping, keyboard ring), session
//! INSPECTOR modal, hover window PREVIEW, NEXT ACTIONS (needs-you strip),
//! SWARM BOARD (Nathan's), RECENT TASKS (+ prompt drawer), MEDIA, optional
//! HEADLESS LANES (Rust extension, section `lanes`, default off).
//!
//! Contract with the shell: `view_*` render from [`ViewCtx`]; [`update`]
//! returns an [`Effect`]. Never import `crate::shell`.

pub mod inspector;
pub mod lanes;
pub mod media;
pub mod needs_you;
pub mod preview;
pub mod quiet;
pub mod recent_tasks;
pub mod sessions;
pub mod swarm_board;

use std::collections::HashSet;
use std::time::Instant;

use chrono::{Local, TimeZone};
use iced::widget::{column, container, mouse_area, row, space, text};
use iced::{mouse, Alignment, Border, Element, Length};
use infomarchy_core::repo::RepoCollision;
use infomarchy_core::session::{AiSession, HostKind};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::{ActionRequest, OmarchyTheme, Snapshot};

use crate::common::{color, Effect, ViewCtx};
use crate::widgets::elide::{elide_right, ADVANCE_EM};
use crate::widgets::{card, MONO_BOLD};

/// Card-local UI state (hover, expanded groups, open modals, search text).
#[derive(Debug, Default, Clone)]
pub struct State {
    pub sessions: sessions::SessionsUi,
    pub inspector: inspector::InspectorUi,
    pub preview: preview::PreviewUi,
    pub swarm: swarm_board::SwarmUi,
    pub recent: recent_tasks::RecentUi,
    pub media: media::MediaUi,
}

impl State {
    /// A modal is open (Esc closes the topmost first: prompt → inspector).
    pub fn has_modal(&self) -> bool {
        self.inspector.is_open() || self.recent.drawer.is_some()
    }

    /// Close the topmost modal; returns false if none was open.
    pub fn close_top_modal(&mut self) -> bool {
        self.swarm.clear_hover();
        if self.recent.drawer.take().is_some() {
            return true;
        }
        self.inspector.close()
    }

    /// Clear all transient hover state across cards (e.g. when privacy turns on).
    pub fn clear_hover(&mut self) {
        self.swarm.clear_hover();
        self.sessions.hovered = None;
        self.sessions.hovered_key = None;
        self.sessions.hovered_provider_toggle = None;
        self.sessions.hovered_member = None;
        self.recent.hovered = None;
        self.preview.clear_all();
    }

    /// Sync the Activity heatmap cell/provider filter into RECENT TASKS.
    pub fn set_activity_filter(&mut self, cell: Option<usize>, provider: Option<String>) {
        self.recent.activity_cell = cell;
        self.recent.activity_provider = provider;
    }

    /// Reconcile card state after a new snapshot or privacy change:
    /// auto-close inspector if its target session exited, force previews off
    /// under privacy, and prune cached preview files for vanished windows.
    pub fn sync_snapshot(&mut self, snapshot: &Snapshot, privacy: bool, now_ms: i64) {
        if self.inspector.is_open()
            && inspector::resolve_session(&self.inspector, &snapshot.ai.sessions).is_none()
        {
            self.inspector.close();
        }
        if privacy {
            self.swarm.clear_hover();
            self.preview.enabled = false;
            self.preview.clear_all();
        } else {
            let live: HashSet<&str> = snapshot
                .ai
                .sessions
                .iter()
                .filter_map(|s| s.window.as_ref().map(|w| w.address.as_str()))
                .filter(|a| !a.is_empty())
                .collect();
            self.preview.prune_missing(&live);
        }
        let _ = now_ms;
    }

    /// True while any card element requires the 30 fps animation clock
    /// (busy session dots, working swarm members, NEXT ACTIONS breathing glow,
    /// or a pending hover preview / confirm countdown).
    pub fn animating(&self, ctx: &ViewCtx<'_>) -> bool {
        if ctx.settings.section_enabled("sessions") {
            if swarm_board::is_active(ctx) {
                if ctx.snapshot.ai.swarms.live.iter().take(2).any(|s| s.counts.working > 0) {
                    return true;
                }
            } else if ctx.snapshot.ai.sessions.iter().any(|s| s.busy) {
                return true;
            }
        }
        if ctx.settings.section_enabled("needs") && needs_you::has_glow(ctx) {
            return true;
        }
        if self.inspector.has_armed_confirm(ctx.now_ms) {
            return true;
        }
        if self.preview.has_pending_debounce(ctx.privacy) {
            return true;
        }
        false
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Sessions(sessions::Msg),
    Inspector(inspector::Msg),
    Preview(preview::Msg),
    NeedsYou(needs_you::Msg),
    Swarm(swarm_board::Msg),
    Recent(recent_tasks::Msg),
    Media(media::Msg),
    Lanes(lanes::Msg),
}

pub fn update(state: &mut State, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::Sessions(m) => {
            sessions::update(&mut state.sessions, &mut state.inspector, &mut state.preview, m, ctx)
        }
        Msg::Inspector(m) => inspector::update(&mut state.inspector, &mut state.preview, m, ctx),
        Msg::Preview(m) => preview::update(&mut state.preview, m, ctx),
        Msg::NeedsYou(m) => needs_you::update(m, ctx),
        Msg::Swarm(m) => swarm_board::update(&mut state.swarm, &mut state.inspector, m, ctx),
        Msg::Recent(m) => recent_tasks::update(&mut state.recent, m, ctx),
        Msg::Media(m) => media::update(&mut state.media, m, ctx),
        Msg::Lanes(m) => lanes::update(&mut state.inspector, m, ctx),
    }
}

pub fn view_sessions<'a>(state: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    sessions::view(&state.sessions, &state.preview, ctx).map(Msg::Sessions)
}

pub fn view_swarm_board<'a>(state: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    swarm_board::view(&state.swarm, ctx).map(Msg::Swarm)
}

pub fn view_needs_you<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    needs_you::view(ctx).map(Msg::NeedsYou)
}

pub fn view_recent<'a>(state: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    recent_tasks::view(&state.recent, ctx).map(Msg::Recent)
}

pub fn view_media<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    media::view(ctx).map(Msg::Media)
}

/// Variant that renders live MPRIS state carried in `state.media`.
pub fn view_media_with<'a>(state: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    media::view_with(&state.media, ctx).map(Msg::Media)
}

pub fn view_lanes<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    lanes::view(ctx).map(Msg::Lanes)
}

/// Modal layer (prompt drawer → session inspector), `None` when closed.
pub fn view_modal<'a>(state: &'a State, ctx: ViewCtx<'a>) -> Option<Element<'a, Msg>> {
    if ctx.settings.section_enabled("recent")
        && let Some(e) = recent_tasks::view_drawer(&state.recent, ctx)
    {
        return Some(e.map(Msg::Recent));
    }
    if ctx.settings.section_enabled("sessions")
        && let Some(e) = inspector::view(&state.inspector, &state.preview, ctx)
    {
        return Some(e.map(Msg::Inspector));
    }
    None
}

// ---------------------------------------------------------------------------
// Shared parity helpers (InfoModel.qml + InfoView.qml)
// ---------------------------------------------------------------------------

/// `InfoModel.plainText(value, limit)`: cap chars and sanitize markup/control characters.
pub(crate) fn plain_text(value: &str, limit: usize) -> String {
    value
        .chars()
        .take(limit)
        .map(|c| match c {
            '<' => '‹',
            '>' => '›',
            '&' => '＆',
            c if (c as u32) < 0x20 || c as u32 == 0x7f => ' ',
            c => c,
        })
        .collect()
}

/// `InfoModel.providerLabel(p)` (UI_SPEC §2.2). Unknown ids keep sanitized raw id.
pub fn provider_label(p: &str) -> String {
    match p.to_ascii_lowercase().as_str() {
        "claude" => "Claude".into(),
        "kimi" => "Kimi".into(),
        "codex" => "Codex".into(),
        "grok" => "Grok".into(),
        "grok-bot" | "grokbot" => "Grok Bot".into(),
        "gemini" => "Gemini".into(),
        "hermes" => "Hermes".into(),
        "muse" => "Muse".into(),
        "antigravity" => "Antigravity".into(),
        "ollama" => "Ollama".into(),
        "opencode" => "opencode".into(),
        "pi" => "Pi".into(),
        "cursor" => "Cursor".into(),
        "aider" => "Aider".into(),
        "copilot" => "Copilot".into(),
        _ => plain_text(p, 64),
    }
}

/// `InfoModel.bytes(n)`.
pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut val = n as f64;
    let mut i = 0;
    while val >= 1024.0 && i < UNITS.len() - 1 {
        val /= 1024.0;
        i += 1;
    }
    if i == 0 || val >= 100.0 {
        format!("{:.0}{}", val, UNITS[i])
    } else {
        format!("{:.1}{}", val, UNITS[i])
    }
}

/// `InfoModel.dur(sec)`: `"2d 3h"` / `"1h 12m"` / `"4m"`.
pub fn format_dur(sec: f64) -> String {
    let sec = if sec.is_finite() && sec > 0.0 { sec.floor() as u64 } else { 0 };
    let d = sec / 86400;
    let h = (sec % 86400) / 3600;
    let m = (sec % 3600) / 60;
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

/// `InfoModel.ago(ts)`: `"14s"` / `"5m"` / `"2h"` / `"3d"`.
pub fn format_ago(ts_ms: i64, now_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::new();
    }
    let s = (now_ms - ts_ms).max(0) / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86400 {
        format!("{}h", s / 3600)
    } else {
        format!("{}d", s / 86400)
    }
}

/// Local `HH:MM` from epoch ms (for SWARM BOARD post timestamps).
pub fn format_hhmm(ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::new();
    }
    match Local.timestamp_millis_opt(ts_ms).single() {
        Some(dt) => dt.format("%H:%M").to_string(),
        None => String::new(),
    }
}

/// Privacy masking: collapse `/home/<user>` prefix to `~`.
pub fn display_path(path: &str, privacy: bool) -> String {
    if !privacy {
        return path.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/home/") {
        let user_len = rest.find('/').unwrap_or(rest.len());
        if user_len > 0 {
            return format!("~{}", &rest[user_len..]);
        }
    }
    path.to_owned()
}

/// Privacy masking for terminal window titles:
/// replaces `/home/[^/\s]+` with `~` and `[A-Za-z0-9._-]+@[A-Za-z0-9._-]+` with `user@host`.
pub fn display_title(title: &str, privacy: bool) -> String {
    if !privacy || title.is_empty() {
        return title.to_owned();
    }
    let step1 = mask_home_paths(title);
    mask_user_at_host(&step1)
}

fn mask_home_paths(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i..].starts_with("/home/") {
            let after = &input[i + 6..];
            let mut end = 0;
            for (idx, ch) in after.char_indices() {
                if ch == '/' || ch.is_whitespace() {
                    break;
                }
                end = idx + ch.len_utf8();
            }
            if end > 0 {
                out.push('~');
                i += 6 + end;
                continue;
            }
        }
        let ch = input[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

fn mask_user_at_host(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;
    while pos < bytes.len() {
        if let Some(rel_at) = input[pos..].find('@') {
            let at = pos + rel_at;
            let mut start = at;
            while start > pos && is_ident_char(bytes[start - 1] as char) {
                start -= 1;
            }
            let mut end = at + 1;
            while end < bytes.len() && is_ident_char(bytes[end] as char) {
                end += 1;
            }
            if start < at && end > at + 1 {
                out.push_str(&input[pos..start]);
                out.push_str("user@host");
                pos = end;
            } else {
                out.push_str(&input[pos..=at]);
                pos = at + 1;
            }
        } else {
            out.push_str(&input[pos..]);
            break;
        }
    }
    out
}

/// `InfoView.obfuscatePrompt`: collapse whitespace, keep first 4 words + `" ···"`.
pub fn obfuscate_prompt(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        String::new()
    } else if words.len() <= 4 {
        words.join(" ")
    } else {
        format!("{} ···", words[..4].join(" "))
    }
}

pub fn display_prompt(text: &str, privacy: bool) -> String {
    if privacy { obfuscate_prompt(text) } else { text.to_owned() }
}

/// Topic is dropped completely under privacy (UI_SPEC §6.4 / InfoView.qml).
pub fn display_topic(topic: &str, privacy: bool) -> String {
    if privacy { String::new() } else { topic.to_owned() }
}

pub fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub fn project_key_session(s: &AiSession) -> &str {
    if !s.repo_root.is_empty() {
        &s.repo_root
    } else if !s.cwd.is_empty() {
        &s.cwd
    } else {
        &s.project
    }
}

pub fn project_key_collision(c: &RepoCollision) -> &str {
    if !c.repo.is_empty() { &c.repo } else { &c.project }
}

pub fn project_matches_key(key: &str, filter: Option<&str>) -> bool {
    let Some(f) = filter.filter(|s| !s.is_empty()) else { return true };
    key == f || (key.starts_with(f) && key.as_bytes().get(f.len()) == Some(&b'/'))
}

pub fn is_valid_id(id: &str) -> bool {
    let len = id.len();
    (8..=128).contains(&len)
        && id.as_bytes().first().is_some_and(|b| b.is_ascii_alphanumeric())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn is_valid_address(address: &str) -> bool {
    let hex = address.strip_prefix("0x").unwrap_or(address);
    !hex.is_empty() && hex.len() <= 32 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn can_resume(provider: &str, session_id: &str) -> bool {
    matches!(
        provider.to_ascii_lowercase().as_str(),
        "claude" | "codex" | "grok" | "opencode" | "claude-attach"
    ) && is_valid_id(session_id)
}

pub fn can_open_project(cwd: &str) -> bool {
    cwd == "~" || cwd.starts_with("~/") || cwd.starts_with('/')
}

pub fn can_stop_session(s: &AiSession) -> bool {
    s.provider == "claude"
        && is_valid_id(&s.job_id)
        && s.hosts.iter().any(|h| h.kind == HostKind::Background)
}

pub fn can_end_process(s: &AiSession) -> bool {
    s.pid > 1 && s.started_at > 0
}

pub fn background_attach_id(s: &AiSession) -> Option<String> {
    if s.provider != "claude" || !s.hosts.iter().any(|h| h.kind == HostKind::Background) {
        return None;
    }
    let id = s
        .hosts
        .iter()
        .find(|h| h.kind == HostKind::Background)
        .and_then(|h| h.attach_id.as_deref())
        .filter(|id| !id.is_empty())
        .unwrap_or(s.session.as_str());
    can_resume("claude-attach", id).then(|| id.to_owned())
}

pub fn is_session_focusable(s: &AiSession) -> bool {
    s.window.as_ref().is_some_and(|w| !w.address.is_empty())
        || s.hosts.iter().any(|h| {
            (h.kind == HostKind::Boomux && h.shell_id.as_deref().is_some_and(|x| !x.is_empty()))
                || (h.kind == HostKind::Background
                    && h.attach_id.as_deref().is_some_and(|x| !x.is_empty()))
        })
}

pub fn host_kind_label(kind: HostKind) -> &'static str {
    match kind {
        HostKind::Herdr => "herdr",
        HostKind::Boomux => "boomux",
        HostKind::Tmux => "tmux",
        HostKind::Background => "background",
        HostKind::Unknown => "",
    }
}

pub fn session_host_label(s: &AiSession) -> String {
    s.hosts
        .iter()
        .map(|h| if !h.label.is_empty() { h.label.as_str() } else { host_kind_label(h.kind) })
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

pub fn session_host_detail(s: &AiSession) -> String {
    s.hosts
        .iter()
        .filter_map(|h| {
            let line = match h.kind {
                HostKind::Boomux => {
                    let sh: String = h.shell_id.as_deref().unwrap_or("—").chars().take(8).collect();
                    let rn: String = h.run_id.as_deref().unwrap_or("—").chars().take(8).collect();
                    format!("Boomux shell {sh} · run {rn}")
                }
                HostKind::Herdr => {
                    let parts: Vec<&str> = [
                        h.workspace_id.as_deref(),
                        h.tab_id.as_deref(),
                        h.pane_id.as_deref(),
                    ]
                    .into_iter()
                    .flatten()
                    .filter(|p| !p.is_empty())
                    .collect();
                    format!("Herdr {}", parts.join(" / "))
                }
                HostKind::Tmux => {
                    let sess = h.session.as_deref().unwrap_or("?");
                    let win = h.window.as_deref().unwrap_or("?");
                    let pane = h.pane.as_deref().unwrap_or("?");
                    let pid = h.pane_id.as_deref().unwrap_or("—");
                    format!("tmux {sess}:{win}.{pane} · pane {pid}")
                }
                HostKind::Background | HostKind::Unknown => {
                    if !h.label.is_empty() {
                        h.label.clone()
                    } else {
                        host_kind_label(h.kind).to_owned()
                    }
                }
            };
            (!line.is_empty()).then_some(line)
        })
        .collect::<Vec<_>>()
        .join("   ·   ")
}

/// Produce the navigation effect for clicking a session card/row.
pub fn focus_session_effect(s: &AiSession) -> Effect {
    if s.window.as_ref().is_none_or(|w| w.address.is_empty()) {
        if let Some(attach_id) = background_attach_id(s) {
            return Effect::Action(ActionRequest::AttachSession { attach_id });
        }
        if !s.hosts.iter().any(|h| h.kind == HostKind::Boomux && h.shell_id.is_some()) {
            return Effect::None;
        }
    }
    Effect::Action(ActionRequest::FocusSession {
        provider: s.provider.clone(),
        pid: s.pid,
        started_at: s.started_at,
    })
}

/// Busy dot pulse alpha: 1.0 → 0.2 → 1.0 over 700 ms each way (linear).
pub fn busy_dot_alpha_at(elapsed_secs: f32, busy: bool) -> f32 {
    if !busy {
        return 1.0;
    }
    let t = elapsed_secs.rem_euclid(1.4);
    if t < 0.7 {
        1.0 - 0.8 * (t / 0.7)
    } else {
        0.2 + 0.8 * ((t - 0.7) / 0.7)
    }
}

pub fn busy_dot_alpha(anim: Instant, busy: bool) -> f32 {
    busy_dot_alpha_at(anim.elapsed().as_secs_f32(), busy)
}

/// Card glow breathing alpha: 0.12 ↔ 0.42 over 1200 ms each way (InOutSine).
pub fn glow_alpha_at(elapsed_secs: f32) -> f32 {
    let t = elapsed_secs.rem_euclid(2.4) / 2.4;
    let wave = 0.5 - 0.5 * (t * std::f32::consts::TAU).cos();
    0.12 + 0.30 * wave
}

pub fn glow_alpha(anim: Instant) -> f32 {
    glow_alpha_at(anim.elapsed().as_secs_f32())
}

/// Qt-compatible `Qt.lighter(color, factor)` (HSV value boost, reducing saturation
/// when value would exceed 1.0 so bright pastels keep their hue).
pub fn lighter(c: Rgba, factor: f32) -> Rgba {
    if factor <= 1.0 {
        return c;
    }
    let max = c.r.max(c.g).max(c.b);
    let min = c.r.min(c.g).min(c.b);
    let delta = max - min;
    let mut s = if max > 0.0 { delta / max } else { 0.0 };
    let h = if delta <= f32::EPSILON {
        0.0
    } else if (max - c.r).abs() <= f32::EPSILON {
        60.0 * (((c.g - c.b) / delta).rem_euclid(6.0))
    } else if (max - c.g).abs() <= f32::EPSILON {
        60.0 * ((c.b - c.r) / delta + 2.0)
    } else {
        60.0 * ((c.r - c.g) / delta + 4.0)
    };
    let mut v = max * factor;
    if v > 1.0 {
        s = (s - (v - 1.0)).max(0.0);
        v = 1.0;
    }
    let chroma = v * s;
    let x = chroma * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = v - chroma;
    let (r1, g1, b1) = match (h as u32) / 60 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    Rgba { r: (r1 + m).clamp(0.0, 1.0), g: (g1 + m).clamp(0.0, 1.0), b: (b1 + m).clamp(0.0, 1.0), a: c.a }
}

/// Estimate the rendered width of a caption tag chip (monospace advance + padding + borders).
pub(crate) fn estimate_tag_width(theme: &OmarchyTheme, label: &str) -> f32 {
    let s = theme.spacing_scale * theme.font_scale;
    let font_px = theme.font_px(font::CAPTION);
    let text_w = label.chars().count() as f32 * font_px * ADVANCE_EM;
    text_w + 2.0 * (spacing::MD * s) + 2.0
}

/// Interactive Tag / chip matching `InfoView.qml` `component Tag`.
pub(crate) fn action_tag<'a, M: Clone + 'a>(
    theme: &OmarchyTheme,
    label: &str,
    tone: Rgba,
    opacity: f32,
    max_width: Option<f32>,
    fill_width: bool,
    on_press: Option<M>,
) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let font_px = theme.font_px(font::CAPTION);
    let pad_x = spacing::MD * s;
    let pad_y = spacing::XS * s;
    let shown = match max_width {
        Some(w) => elide_right(label, (w - 2.0 * pad_x - 2.0).max(0.0), font_px),
        None => label.to_owned(),
    };
    let fill = color(tone.alpha(0.18 * opacity));
    let edge = color(tone.alpha(0.50 * opacity));
    let txt = color(tone.alpha(tone.a * opacity));
    let radius = theme.radius;
    let mut box_w = container(
        text(shown)
            .font(MONO_BOLD)
            .size(font_px)
            .color(txt)
            .align_x(if fill_width { iced::alignment::Horizontal::Center } else { iced::alignment::Horizontal::Left }),
    )
    .padding([pad_y, pad_x])
    .clip(true)
    .style(move |_t| container::Style {
        background: Some(fill.into()),
        border: Border { color: edge, width: 1.0, radius: radius.into() },
        ..Default::default()
    });
    if fill_width {
        box_w = box_w.width(Length::Fill);
    }
    match on_press {
        Some(msg) => mouse_area(box_w)
            .on_press(msg)
            .interaction(mouse::Interaction::Pointer)
            .into(),
        None => box_w.into(),
    }
}

/// Pack chip-like elements with known estimated widths into wrapped horizontal rows
/// (monospaced `Flow` equivalent for iced 0.14 so chips never clip off a card edge).
pub(crate) fn wrap_flow<'a, M: 'a>(
    items: Vec<(f32, Element<'a, M>)>,
    max_width: f32,
    spacing_x: f32,
    spacing_y: f32,
) -> Element<'a, M> {
    let limit = max_width.max(80.0);
    let mut rows: Vec<Element<'a, M>> = Vec::new();
    let mut cur: Vec<Element<'a, M>> = Vec::new();
    let mut cur_w = 0.0f32;
    for (w, el) in items {
        let added = if cur.is_empty() { w } else { spacing_x + w };
        if !cur.is_empty() && cur_w + added > limit {
            rows.push(row(cur).spacing(spacing_x).align_y(Alignment::Center).into());
            cur = Vec::new();
            cur_w = 0.0;
        }
        cur_w += if cur.is_empty() { w } else { spacing_x + w };
        cur.push(el);
    }
    if !cur.is_empty() {
        rows.push(row(cur).spacing(spacing_x).align_y(Alignment::Center).into());
    }
    column(rows).spacing(spacing_y).width(Length::Fill).into()
}

/// Glass card with optional breathing glow ring (UI_SPEC §3 / §5.3).
pub(crate) fn glow_card<'a, M: 'a>(
    ctx: ViewCtx<'a>,
    title: &str,
    hint: &str,
    glow: Option<Rgba>,
    body: Element<'a, M>,
) -> Element<'a, M> {
    let inner = card(ctx.theme, title, hint, body);
    let Some(tone) = glow else { return inner };
    let alpha = glow_alpha(ctx.anim);
    let border_col = color(tone.alpha(alpha));
    let radius = if ctx.theme.radius > 0.0 { ctx.theme.radius + 3.0 } else { 0.0 };
    container(inner)
        .padding(1.0)
        .width(Length::Fill)
        .style(move |_t| container::Style {
            border: Border { color: border_col, width: 2.0, radius: radius.into() },
            ..Default::default()
        })
        .into()
}

/// Thin vertical divider (`fg@0.10`, 1 px).
pub(crate) fn v_divider<'a, M: 'a>(theme: &OmarchyTheme, height: Length) -> Element<'a, M> {
    let col = color(theme.foreground.alpha(0.10));
    container(space().width(1.0).height(height))
        .height(height)
        .style(move |_t| container::Style { background: Some(col.into()), ..Default::default() })
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_masking_matches_qml_spec() {
        // Window titles lose account, host and home path under privacy
        assert_eq!(display_title("larry@box: /home/larry/Projects/x", true), "user@host: ~/Projects/x");
        assert_eq!(display_title("claude — /home/larry/work", true), "claude — ~/work");
        assert_eq!(display_title("Processing… task", true), "Processing… task");
        assert_eq!(display_title("", true), "");
        assert_eq!(display_title("larry@box: /home/larry/Projects/x", false), "larry@box: /home/larry/Projects/x");

        // Paths
        assert_eq!(display_path("/home/nathan/Projects/x", true), "~/Projects/x");
        assert_eq!(display_path("/home/nathan", true), "~");
        assert_eq!(display_path("/home/nathan/Projects/x", false), "/home/nathan/Projects/x");
        assert_eq!(display_path("/tmp/demo", true), "/tmp/demo");

        // Prompts keep first 4 words
        assert_eq!(obfuscate_prompt("one two three four five six seven"), "one two three four ···");
        assert_eq!(obfuscate_prompt("one two three four five"), "one two three four ···");
        assert_eq!(obfuscate_prompt("one two three four"), "one two three four");
        assert_eq!(obfuscate_prompt("one two three"), "one two three");
        assert_eq!(obfuscate_prompt("  one   two  three four   five  "), "one two three four ···");
        assert_eq!(obfuscate_prompt(""), "");

        // Topics dropped under privacy
        assert_eq!(display_topic("secret prompt topic", true), "");
        assert_eq!(display_topic("secret prompt topic", false), "secret prompt topic");
    }

    #[test]
    fn formatting_and_provider_labels() {
        assert_eq!(provider_label("claude"), "Claude");
        assert_eq!(provider_label("grok-bot"), "Grok Bot");
        assert_eq!(provider_label("opencode"), "opencode");
        assert_eq!(provider_label("antigravity"), "Antigravity");
        assert_eq!(provider_label("agy"), "agy");
        assert_eq!(provider_label("<bad>&x"), "‹bad›＆x");

        assert_eq!(format_bytes(512), "512B");
        assert_eq!(format_bytes(1024), "1.0K");
        assert_eq!(format_bytes(912_261_120), "870M");
        assert_eq!(format_bytes(1_288_490_188), "1.2G");

        assert_eq!(format_dur(45.0), "0m");
        assert_eq!(format_dur(3660.0), "1h 1m");
        assert_eq!(format_dur(186_300.0), "2d 3h");

        assert_eq!(format_ago(1_000_000, 1_014_000), "14s");
        assert_eq!(format_ago(1_000_000, 1_300_000), "5m");
        assert_eq!(format_ago(1_000_000, 8_200_000), "2h");
        assert_eq!(format_ago(1_000_000, 173_800_000), "2d");
        assert_eq!(format_ago(0, 1_000_000), "");
    }

    #[test]
    fn animations_stay_in_bounds() {
        assert!((busy_dot_alpha_at(0.0, false) - 1.0).abs() < 1e-5);
        assert!((busy_dot_alpha_at(0.0, true) - 1.0).abs() < 1e-5);
        assert!((busy_dot_alpha_at(0.7, true) - 0.2).abs() < 1e-5);
        assert!((busy_dot_alpha_at(1.4, true) - 1.0).abs() < 1e-5);

        assert!((glow_alpha_at(0.0) - 0.12).abs() < 1e-4);
        assert!((glow_alpha_at(1.2) - 0.42).abs() < 1e-4);
        assert!((glow_alpha_at(2.4) - 0.12).abs() < 1e-4);
    }

    #[test]
    fn project_matching_handles_subdirectories() {
        assert!(project_matches_key("~/Code/atlas", None));
        assert!(project_matches_key("~/Code/atlas", Some("~/Code/atlas")));
        assert!(project_matches_key("~/Code/atlas/sub/dir", Some("~/Code/atlas")));
        assert!(!project_matches_key("~/Code/atlas2", Some("~/Code/atlas")));
    }

    #[test]
    fn modal_stack_closes_prompt_drawer_before_inspector() {
        let mut s = State::default();
        s.inspector.open_pid(42);
        s.recent.drawer = Some("claude:s1:100".into());
        assert!(s.has_modal());
        assert!(s.close_top_modal());
        assert!(s.recent.drawer.is_none());
        assert!(s.inspector.is_open());
        assert!(s.close_top_modal());
        assert!(!s.has_modal());
        assert!(!s.close_top_modal());
    }

    #[test]
    fn all_card_views_render_cleanly_across_widths_and_privacy_modes() {
        use infomarchy_core::recent::RecentTask;
        use infomarchy_core::repo::RepoCollision;
        use infomarchy_core::session::{GitState, SessionHost, SessionResources, WindowRef};
        use infomarchy_core::swarm::{MemberState, Swarm, SwarmBrief, SwarmCounts, SwarmMember, SwarmPost, SwarmThread};
        use infomarchy_core::DashboardSettings;

        let mut snap = Snapshot { ts: 1_700_000_000_000, ..Default::default() };
        let sess = AiSession {
            provider: "claude".into(),
            pid: 101,
            cwd: "/home/nathan/Projects/infomarchy-rust".into(),
            project: "infomarchy-rust".into(),
            headless: true,
            model: "claude-opus-5-6".into(),
            started_at: snap.ts - 600_000,
            uptime_sec: 600.0,
            session: "sess_1234567890abcdef".into(),
            busy: true,
            topic: "Implementing iced 0.14 cards with full parity".into(),
            topic_at: snap.ts - 10_000,
            attention: "waiting".into(),
            attention_reason: "needs your approval".into(),
            attention_action: "answer".into(),
            attention_detail: "approve command".into(),
            window: Some(WindowRef { address: "0xabc1".into(), title: "nathan@box: /home/nathan/x".into(), class: "kitty".into(), workspace: 2 }),
            hosts: vec![SessionHost { kind: HostKind::Tmux, label: "tmux dev:1.0".into(), session: Some("dev".into()), window: Some("1".into()), pane: Some("0".into()), pane_id: Some("%1".into()), attached: Some(true), ..Default::default() }],
            resources: Some(SessionResources { cpu_pct: 12.3, rss: 500_000_000, processes: 4, gpu_memory: Some(256_000_000) }),
            git: Some(GitState { branch: "rust-rewrite".into(), dirty: 3, ahead: 1, ..Default::default() }),
            ..Default::default()
        };
        snap.ai.sessions.push(sess.clone());
        snap.ai.attention.push(sess.clone());
        snap.ai.collisions.push(RepoCollision { repo: "~/Projects/x".into(), project: "x".into(), agents: vec![] });
        snap.ai.recent.push(RecentTask {
            provider: "claude".into(),
            ts: snap.ts - 30_000,
            project: "~/Projects/infomarchy-rust".into(),
            text: "one two three four five six seven".into(),
            session: sess.session.clone(),
            activity_cell: 10,
            live: true,
            window: sess.window.clone(),
            pid: Some(101),
        });
        let swarm = Swarm {
            id: "sw-1".into(),
            title: "Rewrite Infomarchy dashboard in Rust".into(),
            goal: "Standalone iced_layershell rewrite".into(),
            session_pid: Some(101),
            stalled: true,
            last_activity_at: Some(snap.ts - 14_000),
            counts: SwarmCounts { tasks: 6, done: 2, working: 3, review: 1, ..Default::default() },
            threads: vec![SwarmThread { id: "w2".into(), title: "Wave 2".into(), total: 6, done: 2 }],
            members: vec![
                SwarmMember { name: "coordinator".into(), role: "coordinator".into(), state: MemberState::Waiting, task: "Coordinator".into(), now: "Monitoring".into(), active_at: Some(snap.ts - 5_000), ..Default::default() },
                SwarmMember { name: "ui-cards".into(), role: "worker".into(), thread: "w2".into(), state: MemberState::Working, task: "Cards".into(), now: "Building views".into(), tag: "ready".into(), active_at: Some(snap.ts - 10_000), ..Default::default() },
            ],
            retired: vec!["spec-actions".into()],
            posts: vec![SwarmPost { seq: 30, ts: Some(snap.ts - 14_000), agent: "ui-cards".into(), to: "coordinator".into(), tag: "done".into(), text: "All cards built".into() }],
            ..Default::default()
        };
        snap.ai.swarms.live.push(swarm.clone());
        snap.ai.swarms.live.push(Swarm { id: "sw-2".into(), ..swarm });
        snap.ai.swarms.more.push(SwarmBrief { title: "Overflow".into(), working: 1 });

        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let mut state = State::default();
        state.inspector.open_session(&sess);
        state.recent.drawer = Some(snap.ai.recent[0].pin_key());

        for (width, privacy) in [(640.0, false), (1920.0, false), (2560.0, true), (0.0, true)] {
            let ctx = ViewCtx {
                snapshot: &snap,
                settings: &settings,
                theme: &theme,
                privacy,
                keyboard_available: true,
                now_ms: snap.ts,
                anim: Instant::now(),
                width,
                project_filter: None,
                selected_pid: Some(101),
            };
            let _ = view_swarm_board(&state, ctx);
            let _ = view_sessions(&state, ctx);
            let _ = view_needs_you(ctx);
            let _ = view_recent(&state, ctx);
            let _ = view_media(ctx);
            let _ = view_media_with(&state, ctx);
            let _ = view_lanes(ctx);
            assert!(view_modal(&state, ctx).is_some());
        }
    }
}
