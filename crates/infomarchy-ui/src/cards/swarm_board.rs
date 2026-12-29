//! SWARM BOARD (UI_SPEC §5.2, Nathan's centerpiece):
//! Replaces LIVE AI SESSIONS while ≥ 1 agy swarm is live.
//! - Up to 2 live swarms rendered side by side in equal columns (+ `"+N more"`
//!   in the header hint when >2).
//! - Header: `SWARM BOARD`, right hint: `N swarms · W working · R in review · ... · left focus · right inspect`.
//! - Per-swarm panel: bold title (f22), right summary (`d/t done · N working · N review · last post Xs`),
//!   optional red `STALLED`, goal line (blanked under privacy), per-member table rows
//!   (pulsing/colored state glyph · hashed-color bold name · task · `[tag] now` · elapsed age),
//!   `idle (N) / retired (M)` line, and color-coded `#seq HH:MM agent → target [tag] message` feed.
//! - Hovering a member or post displays full wrapped detail in the posts pane.
//! - Bottom other-sessions chip row for non-swarm live sessions.
//! - Left click focuses coordinator; right click opens the Session Inspector.

use std::collections::{HashMap, HashSet};

use iced::border::Radius;
use iced::widget::{column, container, mouse_area, row, space, text};
use iced::{mouse, Alignment, Border, Element, Length, Padding};
use infomarchy_core::session::AiSession;
use infomarchy_core::swarm::{MemberState, Swarm, SwarmBoardState, SwarmMember, SwarmPost, SwarmThread, SHOWN_SWARMS};
use infomarchy_core::theme::{spacing, Rgba};
use infomarchy_core::{ActionRequest, OmarchyTheme};

use super::inspector::InspectorUi;
use super::quiet::{build_session_list, SessionDisplayItem};
use super::{
    action_tag, busy_dot_alpha, display_topic, focus_session_effect, format_ago, format_hhmm,
    lighter, provider_label, v_divider,
};
use crate::common::{color, Effect, ViewCtx};
use crate::widgets::elide::{elide_right, ADVANCE_EM};
use crate::widgets::{card, MONO, MONO_BOLD};

/// Identifies which element in a swarm panel triggered hover detail so exit
/// events from one sibling never clobber a newly hovered sibling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoverSource {
    Member(String),
    Post(u64),
}

/// Scope of a hover-exit event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoverClear {
    /// Clear only if the currently active hover source matches exactly.
    Exact(HoverSource),
    /// Clear only if the currently active hover source is any post (fired when
    /// the pointer leaves the persistent posts container).
    AnyPost,
    /// Clear any hover detail for this swarm panel (fired when leaving the panel).
    Panel,
}

#[derive(Debug, Default, Clone)]
pub struct SwarmUi {
    /// Kept for API compatibility with initial stub.
    pub expanded: Option<String>,
    /// `(swarm_id, detail_text)` shown in place of that panel's post feed while hovering.
    pub hovered_detail: Option<(String, String)>,
    /// Source that owns `hovered_detail` (prevents stale/sibling exits from clobbering).
    pub hovered_source: Option<(String, HoverSource)>,
}

impl SwarmUi {
    pub fn clear_hover(&mut self) {
        self.hovered_detail = None;
        self.hovered_source = None;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Focus { swarm_id: String },
    Inspect { swarm_id: String },
    HoverDetail { swarm_id: String, detail: Option<String> },
    EnterHover { swarm_id: String, source: HoverSource, detail: String },
    ClearHover { swarm_id: String, clear: HoverClear },
    FocusOtherSession { pid: i32, provider: String, session: String },
    InspectOtherSession { pid: i32, provider: String, session: String },
}

pub fn update(
    ui: &mut SwarmUi,
    inspector: &mut InspectorUi,
    msg: Msg,
    ctx: &ViewCtx<'_>,
) -> Effect {
    match msg {
        Msg::HoverDetail { swarm_id, detail } => {
            match detail {
                Some(text) => {
                    ui.hovered_detail = Some((swarm_id, text));
                    ui.hovered_source = None;
                }
                None => {
                    if ui.hovered_detail.as_ref().is_some_and(|(id, _)| id == &swarm_id) {
                        ui.clear_hover();
                    }
                }
            }
            Effect::None
        }
        Msg::EnterHover { swarm_id, source, detail } => {
            ui.hovered_detail = Some((swarm_id.clone(), detail));
            ui.hovered_source = Some((swarm_id, source));
            Effect::None
        }
        Msg::ClearHover { swarm_id, clear } => {
            let matches_swarm = ui.hovered_detail.as_ref().is_some_and(|(id, _)| id == &swarm_id);
            if matches_swarm {
                let should_clear = match clear {
                    HoverClear::Panel => true,
                    HoverClear::AnyPost => matches!(
                        ui.hovered_source.as_ref(),
                        Some((id, HoverSource::Post(_))) if id == &swarm_id
                    ),
                    HoverClear::Exact(src) => ui
                        .hovered_source
                        .as_ref()
                        .is_some_and(|(id, s)| id == &swarm_id && s == &src),
                };
                if should_clear {
                    ui.clear_hover();
                }
            }
            Effect::None
        }
        Msg::Inspect { swarm_id } => {
            ui.expanded = Some(swarm_id.clone());
            let pid = ctx
                .snapshot
                .ai
                .swarms
                .live
                .iter()
                .find(|s| s.id == swarm_id)
                .and_then(|s| s.session_pid);
            if let Some(pid) = pid {
                if let Some(sess) = ctx.snapshot.ai.sessions.iter().find(|s| s.pid == pid) {
                    inspector.open_session(sess);
                } else {
                    inspector.open_pid(pid);
                }
            }
            Effect::None
        }
        Msg::Focus { swarm_id } => {
            let pid = ctx
                .snapshot
                .ai
                .swarms
                .live
                .iter()
                .find(|s| s.id == swarm_id)
                .and_then(|s| s.session_pid);
            if let Some(p) = pid
                && let Some(sess) = ctx.snapshot.ai.sessions.iter().find(|s| s.pid == p)
            {
                let eff = focus_session_effect(sess);
                if eff != Effect::None {
                    return eff;
                }
            }
            Effect::Action(ActionRequest::FocusSwarm { swarm_id, pid })
        }
        Msg::FocusOtherSession { pid, provider, session } => {
            if let Some(s) = find_session(&ctx.snapshot.ai.sessions, pid, &provider, &session) {
                focus_session_effect(s)
            } else {
                Effect::None
            }
        }
        Msg::InspectOtherSession { pid, provider, session } => {
            if let Some(s) = find_session(&ctx.snapshot.ai.sessions, pid, &provider, &session) {
                inspector.open_session(s);
            } else {
                inspector.open_pid(pid);
            }
            Effect::None
        }
    }
}

fn find_session<'a>(
    sessions: &'a [AiSession],
    pid: i32,
    provider: &str,
    session_id: &str,
) -> Option<&'a AiSession> {
    sessions
        .iter()
        .find(|s| s.pid == pid && s.provider == provider && s.session == session_id)
        .or_else(|| sessions.iter().find(|s| s.pid == pid && s.provider == provider))
        .or_else(|| sessions.iter().find(|s| s.pid == pid))
}

/// True when the swarm board should replace the LIVE AI SESSIONS card.
pub fn is_active(ctx: &ViewCtx<'_>) -> bool {
    ctx.settings.section_enabled("sessions") && !ctx.snapshot.ai.swarms.live.is_empty()
}

// ---------------------------------------------------------------------------
// Pure formatting & layout logic (exact InfoView.qml parity, unit-tested)
// ---------------------------------------------------------------------------

pub fn swarm_glyph(m: &SwarmMember) -> &'static str {
    if m.stale {
        return "●";
    }
    match m.state {
        MemberState::Working => "●",
        MemberState::Review => "◐",
        MemberState::Waiting => "○",
        MemberState::Queued | MemberState::Killed => "·",
        MemberState::Done => "✓",
        MemberState::Error => "✕",
    }
}

/// Font size for text state glyphs (all rendered at uniform `base_px` so baselines align).
/// Review (`◐`) uses a centered geometric half-filled circle widget matching `●`.
pub fn swarm_glyph_size(_m: &SwarmMember, base_px: f32) -> f32 {
    base_px
}

/// Geometric half-filled circle (`◐`) matching `●`'s visual diameter (~9 px at fs=1)
/// and centered cleanly on the row without font-baseline drift.
fn review_glyph_dot<'a, M: 'a>(tone: Rgba, fs: f32) -> Element<'a, M> {
    let diameter = (9.0 * fs).round().max(6.0);
    let r = diameter / 2.0;
    let half_w = (diameter / 2.0).ceil();
    let stroke = (1.4 * fs).max(1.0);
    let col = color(tone);
    let left_half = container(space().width(half_w).height(diameter)).style(move |_t| {
        container::Style {
            background: Some(col.into()),
            border: Border {
                radius: Radius { top_left: r, top_right: 0.0, bottom_right: 0.0, bottom_left: r },
                ..Default::default()
            },
            ..Default::default()
        }
    });
    container(left_half)
        .width(Length::Fixed(diameter))
        .height(Length::Fixed(diameter))
        .clip(true)
        .style(move |_t| container::Style {
            border: Border { color: col, width: stroke, radius: r.into() },
            ..Default::default()
        })
        .into()
}

/// Compact counts string preserving `"last post Xs"` on narrow/portrait panels
/// (`"20/27 · 5w · 2r · last post 1m"`).
fn compact_counts_text(counts: &str) -> String {
    counts
        .replace(" done", "")
        .replace(" working", "w")
        .replace(" review", "r")
        .replace(" error", "e")
}

/// Fit swarm panel title and right-aligned counts into `panel_w` on a single
/// line so counts never wrap onto the goal line and `"last post Xs"` stays
/// visible on portrait outputs (DP-1 1440px).
pub fn fit_header_texts(
    title: &str,
    counts: &str,
    stalled: bool,
    panel_w: f32,
    f22: f32,
    f15: f32,
    md: f32,
) -> (String, String) {
    let fs = (f15 / 15.0).max(0.5);
    let stalled_w = if stalled { "STALLED".len() as f32 * f15 * ADVANCE_EM + md } else { 0.0 };
    let avail = (panel_w - stalled_w - md).max(40.0);
    let min_title_w = (100.0 * fs).min(panel_w * 0.28).max(48.0);
    let counts_w = counts.chars().count() as f32 * f15 * ADVANCE_EM;

    // 1. Wide/normal panels (and portrait with short counts): keep full counts verbatim.
    if avail - counts_w >= min_title_w {
        let title_w = (avail - counts_w - f22 * ADVANCE_EM * 0.5).max(40.0);
        return (elide_right(title, title_w, f22), counts.to_owned());
    }

    // 2. Portrait panels with long counts: shorten stat labels while keeping `last post Xs` intact.
    let compact = compact_counts_text(counts);
    let compact_w = compact.chars().count() as f32 * f15 * ADVANCE_EM;
    if avail - compact_w >= min_title_w {
        let title_w = (avail - compact_w - f22 * ADVANCE_EM * 0.5).max(40.0);
        return (elide_right(title, title_w, f22), compact);
    }

    // 3. Ultra-narrow displays (e.g. 640×480 DP-2): elide both cleanly.
    let title_w = (avail * 0.36).max(40.0);
    let counts_budget = (avail - title_w - md).max(32.0);
    (elide_right(title, title_w, f22), elide_right(&compact, counts_budget, f15))
}

/// Resolve hover detail text for rendering. Under `privacy == true`, NEVER
/// return stored unmasked hover text: re-derive the privacy-masked detail from
/// `hovered_source` (task/now/post text blanked), or suppress if untyped.
pub fn visible_hover_detail(ui: &SwarmUi, swarm: &Swarm, privacy: bool) -> Option<String> {
    let (id, raw) = ui.hovered_detail.as_ref()?;
    if id != &swarm.id {
        return None;
    }
    if !privacy {
        return Some(raw.clone());
    }
    let (_, src) = ui.hovered_source.as_ref().filter(|(sid, _)| sid == &swarm.id)?;
    match src {
        HoverSource::Member(name) => swarm
            .members
            .iter()
            .find(|m| m.name == *name)
            .map(|m| member_hover_detail(m, true)),
        HoverSource::Post(seq) => swarm
            .posts
            .iter()
            .find(|p| p.seq == *seq)
            .map(|p| post_hover_detail(p, true)),
    }
}

/// Stable height for the posts pane so swapping between the post feed and
/// hover detail never shrinks the container out from under the cursor.
pub fn posts_pane_height(
    single: bool,
    feed_rows: usize,
    used_roster_h: f32,
    lh22: f32,
    showing_detail: bool,
) -> f32 {
    let min_rows = if feed_rows > 0 || showing_detail { feed_rows.max(3) } else { 0 };
    let feed_h = (min_rows as f32) * lh22;
    if single { used_roster_h.max(feed_h) } else { feed_h }
}

pub fn swarm_state_color(m: &SwarmMember, theme: &OmarchyTheme) -> Rgba {
    if m.stale {
        return theme.yellow;
    }
    match m.state {
        MemberState::Working => theme.green,
        MemberState::Review => theme.yellow,
        MemberState::Waiting => theme.text_dim(),
        MemberState::Queued | MemberState::Done | MemberState::Killed => theme.text_faint(),
        MemberState::Error => theme.red,
    }
}

pub fn swarm_tag_color(tag: &str, theme: &OmarchyTheme) -> Rgba {
    match tag {
        "done" => theme.green,
        "ready" | "interim" => theme.yellow,
        "published" => theme.cyan,
        "stall" => theme.red,
        _ => theme.text_dim(),
    }
}

/// Stable per-name colour from `[blue, cyan, magenta]` (and `lighter(1.35)`
/// when `(h / 3) % 2 == 1`). Coordinator uses `foreground`; green/yellow/red
/// remain reserved for status.
pub fn swarm_name_color(name: &str, role: &str, theme: &OmarchyTheme) -> Rgba {
    if role == "coordinator" {
        return theme.foreground;
    }
    let h = name
        .encode_utf16()
        .fold(0u32, |acc, c| acc.wrapping_mul(31).wrapping_add(u32::from(c)));
    let palette = [theme.blue, theme.cyan, theme.magenta];
    let base = palette[(h % 3) as usize];
    if (h / 3) % 2 == 1 { lighter(base, 1.35) } else { base }
}

pub fn swarm_text(s: &str, privacy: bool) -> String {
    if privacy { String::new() } else { s.to_owned() }
}

/// Thread progress bar `"▰▰▰▱▱ d/t"` (capped at 10 segments).
pub fn swarm_bar(done: u32, total: u32) -> String {
    let n = total.min(10);
    let d = if total > 0 {
        ((f64::from(done) / f64::from(total)) * f64::from(n)).round() as u32
    } else {
        0
    };
    let mut s = String::with_capacity(n as usize * 3 + 12);
    for i in 0..n {
        s.push(if i < d { '▰' } else { '▱' });
    }
    s.push(' ');
    s.push_str(&format!("{done}/{total}"));
    s
}

/// Right-aligned per-swarm summary: `"3/7 done · 3 working · 1 review · last post 14s"`.
pub fn swarm_counts_text(s: &Swarm, now_ms: i64) -> String {
    let c = &s.counts;
    let mut parts = vec![format!("{}/{} done", c.done, c.tasks)];
    if c.working > 0 {
        parts.push(format!("{} working", c.working));
    }
    if c.review > 0 {
        parts.push(format!("{} review", c.review));
    }
    if c.error > 0 {
        parts.push(format!("{} error", c.error));
    }
    if let Some(last) = s.last_activity_at {
        let ts = s.posts.first().and_then(|p| p.ts).unwrap_or(last);
        let ago = format_ago(ts, now_ms);
        if !ago.is_empty() {
            parts.push(format!("last post {ago}"));
        }
    }
    parts.join(" · ")
}

/// Card header right hint matching Nathan's screenshot & `InfoView.qml`.
pub fn swarm_header_hint(board: &SwarmBoardState, other_sessions: usize) -> String {
    let shown: Vec<&Swarm> = board.live.iter().take(SHOWN_SWARMS).collect();
    let working: u32 = shown.iter().map(|s| s.counts.working).sum();
    let review: u32 = shown.iter().map(|s| s.counts.review).sum();
    let n = shown.len();
    let mut parts = vec![
        format!("{n} {}", if n == 1 { "swarm" } else { "swarms" }),
        format!("{working} working"),
    ];
    if review > 0 {
        parts.push(format!("{review} in review"));
    }
    if other_sessions > 0 {
        parts.push(format!("+{other_sessions} {}", if other_sessions == 1 { "session" } else { "sessions" }));
    }
    if !board.more.is_empty() {
        let more_list: Vec<String> = board
            .more
            .iter()
            .map(|m| format!("{} · {} working", m.title, m.working))
            .collect();
        parts.push(format!("+{} more: {}", board.more.len(), more_list.join(", ")));
    }
    parts.push("left focus · right inspect".into());
    parts.join(" · ")
}

#[derive(Debug, Clone, PartialEq)]
pub enum RosterRow<'a> {
    Thread(&'a SwarmThread),
    Member(&'a SwarmMember),
}

#[derive(Debug, Clone, PartialEq)]
pub struct RosterLayout<'a> {
    pub rows: Vec<RosterRow<'a>>,
    pub folded: Vec<&'a str>,
}

fn member_priority(m: &SwarmMember) -> i32 {
    if m.role == "coordinator" {
        return 1000;
    }
    let base = match m.state {
        MemberState::Error => 90,
        MemberState::Working => 80,
        MemberState::Review => 60,
        MemberState::Waiting => 50,
        MemberState::Queued => 30,
        MemberState::Done => 10,
        MemberState::Killed => 0,
    };
    base + if m.stale { 5 } else { 0 }
}

/// `InfoView.swarmRows(swarm, budget)`: drop thread headers first if rows exceed
/// `budget`, then fold lowest-ranked members into `folded` (coordinator never).
pub fn swarm_rows<'a>(swarm: &'a Swarm, budget: usize) -> RosterLayout<'a> {
    let threads: HashMap<&str, &'a SwarmThread> =
        swarm.threads.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut keep: Vec<&'a SwarmMember> = swarm.members.iter().collect();
    let mut folded: Vec<&'a str> = Vec::new();

    let build = |members: &[&'a SwarmMember], with_headers: bool| -> Vec<RosterRow<'a>> {
        let mut rows = Vec::new();
        let mut last: Option<&str> = None;
        for &m in members {
            if with_headers
                && !m.thread.is_empty()
                && last != Some(m.thread.as_str())
                && let Some(&th) = threads.get(m.thread.as_str())
            {
                rows.push(RosterRow::Thread(th));
            }
            last = if m.thread.is_empty() { None } else { Some(m.thread.as_str()) };
            rows.push(RosterRow::Member(m));
        }
        rows
    };

    let mut rows = build(&keep, true);
    if rows.len() > budget {
        rows = build(&keep, false);
    }
    let min_budget = budget.max(1);
    while keep.len() > 1 && keep.len() > min_budget {
        let mut lo = 0usize;
        let mut lo_rank = i32::MAX;
        for k in (0..keep.len()).rev() {
            let r = member_priority(keep[k]);
            if r < lo_rank {
                lo_rank = r;
                lo = k;
            }
        }
        folded.push(keep[lo].name.as_str());
        keep.remove(lo);
        rows = build(&keep, false);
    }
    RosterLayout { rows, folded }
}

pub fn idle_retired_line(folded: &[&str], retired: &[String]) -> String {
    let mut out = String::new();
    if !folded.is_empty() {
        out.push_str(&format!("idle ({}): {}", folded.len(), folded.join(", ")));
        if !retired.is_empty() {
            out.push_str("   ");
        }
    }
    if !retired.is_empty() {
        out.push_str(&format!("retired ({}): {}", retired.len(), retired.join(", ")));
    }
    out
}

pub fn member_hover_detail(m: &SwarmMember, privacy: bool) -> String {
    let state = match m.state {
        MemberState::Working => "working",
        MemberState::Review => "review",
        MemberState::Waiting => "waiting",
        MemberState::Queued => "queued",
        MemberState::Done => "done",
        MemberState::Error => "error",
        MemberState::Killed => "killed",
    };
    let stale_s = if m.stale { " (silent >10m)" } else { "" };
    let seq_s = m.last_post_seq.map_or_else(String::new, |n| format!(" · last post #{n}"));
    let tag_s = if m.tag.is_empty() { String::new() } else { format!("[{}] ", m.tag) };
    format!(
        "{} · {state}{stale_s}{seq_s}\ntask: {}\nnow: {tag_s}{}",
        m.name,
        swarm_text(&m.task, privacy),
        swarm_text(&m.now, privacy),
    )
}

pub fn post_hover_detail(p: &SwarmPost, privacy: bool) -> String {
    let to_s = if p.to.is_empty() { String::new() } else { format!(" → {}", p.to) };
    let tag_s = if p.tag.is_empty() { String::new() } else { format!(" [{}]", p.tag) };
    format!("#{} {}{to_s}{tag_s}\n{}", p.seq, p.agent, swarm_text(&p.text, privacy))
}

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

pub fn view<'a>(ui: &'a SwarmUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let board = &ctx.snapshot.ai.swarms;
    let live: Vec<&'a Swarm> = board.live.iter().take(SHOWN_SWARMS).collect();
    let single = live.len() <= 1;

    let owner_pids: HashSet<i32> = live.iter().filter_map(|s| s.session_pid).collect();
    let session_view = build_session_list(
        &ctx.snapshot.ai.sessions,
        ctx.settings,
        ctx.project_filter,
        ctx.now_ms,
    );
    let other_sessions: Vec<SessionDisplayItem<'a>> = session_view
        .visible
        .into_iter()
        .filter(|item| !owner_pids.contains(&item.pid()))
        .collect();
    let other_count = other_sessions.len();

    let fs = ctx.theme.font_scale;
    let pad = ctx.sp(spacing::XL);
    let gap = ctx.sp(spacing::LG);
    let inner_w = (ctx.width - 2.0 * pad - 2.0).max(240.0);
    let panel_gap = gap * 2.0;
    let panel_w = if single {
        inner_w
    } else {
        ((inner_w - panel_gap - 1.0) / 2.0).floor().max(180.0)
    };

    let mut panel_row = row![].spacing(gap);
    let mut built_panels: Vec<(f32, Element<'a, Msg>)> = Vec::with_capacity(live.len());
    for swarm in &live {
        built_panels.push(view_panel(ui, swarm, single, panel_w, ctx));
    }
    let divider_h = built_panels.iter().map(|(h, _)| *h).fold(0.0f32, f32::max).max(120.0);
    for (idx, (_, panel_el)) in built_panels.into_iter().enumerate() {
        if idx > 0 {
            panel_row = panel_row.push(v_divider(ctx.theme, Length::Fixed(divider_h)));
        }
        panel_row = panel_row.push(panel_el);
    }

    let mut body = column![panel_row].spacing(ctx.sp(spacing::SM)).width(Length::Fill);

    if !other_sessions.is_empty() || !board.more.is_empty() {
        let f15 = (15.0 * fs).round();
        let lh22 = (22.0 * fs).round();
        let chip_spacing = (28.0 * fs).round();
        let mut chips = row![].spacing(chip_spacing).align_y(Alignment::Center);
        let mut used_w = 0.0f32;
        if !board.more.is_empty() {
            let more_lbl = format!("+{} more", board.more.len());
            used_w += super::estimate_tag_width(ctx.theme, &more_lbl) + chip_spacing;
            chips = chips.push(action_tag(
                ctx.theme,
                &more_lbl,
                ctx.theme.cyan,
                1.0,
                None,
                false,
                None,
            ));
        }
        for item in other_sessions {
            let s = item.primary_session();
            let busy = !item.is_group() && s.busy;
            let dot = if busy { "● " } else { "○ " };
            let topic = display_topic(&s.topic, ctx.privacy);
            let mut label = format!("{dot}{} · {}", provider_label(&s.provider), s.project);
            if !topic.is_empty() {
                label.push_str(" · ");
                label.push_str(&topic);
            }
            if s.activity_at > 0 {
                let ago = format_ago(s.activity_at, ctx.now_ms);
                if !ago.is_empty() {
                    label.push_str(" · ");
                    label.push_str(&ago);
                }
            }
            let remaining = inner_w - used_w;
            if remaining < 60.0 {
                break;
            }
            let shown = elide_right(&label, remaining.min(inner_w * 0.5), f15);
            let est_w = shown.chars().count() as f32 * f15 * ADVANCE_EM;
            used_w += est_w + chip_spacing;
            let col = if busy { ctx.theme.provider_color(&s.provider) } else { ctx.theme.text_dim() };
            let chip_el = mouse_area(
                container(text(shown).font(MONO).size(f15).color(color(col)))
                    .height(Length::Fixed(lh22))
                    .align_y(Alignment::Center),
            )
            .on_press(Msg::FocusOtherSession {
                pid: s.pid,
                provider: s.provider.clone(),
                session: s.session.clone(),
            })
            .on_right_press(Msg::InspectOtherSession {
                pid: s.pid,
                provider: s.provider.clone(),
                session: s.session.clone(),
            })
            .interaction(mouse::Interaction::Pointer);
            chips = chips.push(chip_el);
        }
        body = body.push(container(chips).width(Length::Fill).clip(true));
    }

    let hint_full = swarm_header_hint(board, other_count);
    let hint_max_w = (inner_w - 130.0 * fs).max(80.0);
    let hint = elide_right(&hint_full, hint_max_w, ctx.px(infomarchy_core::theme::font::CAPTION));

    card(ctx.theme, "SWARM BOARD", &hint, body.into())
}

fn view_panel<'a>(
    ui: &'a SwarmUi,
    swarm: &'a Swarm,
    single: bool,
    panel_w: f32,
    ctx: ViewCtx<'a>,
) -> (f32, Element<'a, Msg>) {
    let fs = ctx.theme.font_scale;
    let f22 = (22.0 * fs).round();
    let f18 = (18.0 * fs).round();
    let f15 = (15.0 * fs).round();
    let lh32 = (32.0 * fs).round();
    let lh28 = (28.0 * fs).round();
    let lh22 = (22.0 * fs).round();
    let sm = ctx.sp(spacing::SM);
    let md = ctx.sp(spacing::MD);
    let panel_gap = ctx.sp(spacing::LG) * 2.0;

    // Header row: title (f22 bold fg) + optional STALLED (f15 bold red) + counts (f15 dim)
    // Both title and counts are fitted + non-wrapping + clipped to `lh32` so
    // counts never wrap onto the goal line on portrait displays (DP-1 1440px).
    let counts_raw = swarm_counts_text(swarm, ctx.now_ms);
    let (title_str, counts_str) =
        fit_header_texts(&swarm.title, &counts_raw, swarm.stalled, panel_w, f22, f15, md);

    let mut header_row = row![
        text(title_str)
            .font(MONO_BOLD)
            .size(f22)
            .wrapping(text::Wrapping::None)
            .color(color(ctx.theme.foreground)),
        space::horizontal(),
    ]
    .spacing(md)
    .align_y(Alignment::Center)
    .height(Length::Fixed(lh32));
    if swarm.stalled {
        header_row = header_row.push(
            text("STALLED")
                .font(MONO_BOLD)
                .size(f15)
                .wrapping(text::Wrapping::None)
                .color(color(ctx.theme.red)),
        );
    }
    header_row = header_row.push(
        text(counts_str)
            .font(MONO)
            .size(f15)
            .wrapping(text::Wrapping::None)
            .color(color(ctx.theme.text_dim())),
    );
    let header = container(header_row)
        .width(Length::Fixed(panel_w))
        .height(Length::Fixed(lh32))
        .clip(true);

    // Goal subtitle line (f15 dim, blanked under privacy)
    let goal_shown = elide_right(&swarm_text(&swarm.goal, ctx.privacy), panel_w, f15);
    let goal_el = container(
        text(goal_shown)
            .font(MONO)
            .size(f15)
            .wrapping(text::Wrapping::None)
            .color(color(ctx.theme.text_dim())),
    )
    .width(Length::Fixed(panel_w))
    .height(Length::Fixed(lh22))
    .align_y(Alignment::Center)
    .clip(true);

    // Budget for roster rows (capped around 30% of 1440p desk ≈ 410px body)
    let roster_w = if single { (panel_w * 0.58).floor() } else { panel_w };
    let posts_w = if single { (panel_w - roster_w - panel_gap - 1.0).max(120.0) } else { panel_w };
    let cap_body_h = (410.0 * fs).round();
    let roster_top = lh32 + lh22 + sm;
    let min_posts_h = if single { 0.0 } else { 3.0 * lh22 + sm };
    let budget = (((cap_body_h - roster_top - lh22 - min_posts_h) / lh28).floor() as isize).max(1) as usize;
    let layout = swarm_rows(swarm, budget);
    let idle_str = idle_retired_line(&layout.folded, &swarm.retired);

    // Roster columns (exact InfoView.qml proportions, clamped safely on narrow widths)
    let col_glyph = (22.0 * fs).round();
    let col_age = (56.0 * fs).round();
    let col_name = (250.0 * fs).round().min((roster_w * 0.28).max(90.0));
    let rem = (roster_w - col_glyph - col_name - col_age).max(80.0);
    let col_task = (rem * 0.42).floor();
    let col_now = (rem - col_task - sm).max(30.0);

    let mut roster_col = column![].spacing(0.0).width(Length::Fixed(roster_w));
    for r in &layout.rows {
        match r {
            RosterRow::Thread(th) => {
                let bar = swarm_bar(th.done, th.total);
                let bar_w = bar.chars().count() as f32 * f18 * ADVANCE_EM;
                let th_title = elide_right(&th.title, (roster_w - bar_w - md).max(40.0), f18);
                let bar_col = if th.done >= th.total { ctx.theme.green } else { ctx.theme.text_dim() };
                let row_el = row![
                    text(th_title).font(MONO_BOLD).size(f18).color(color(ctx.theme.text_dim())),
                    space::horizontal(),
                    text(bar).font(MONO).size(f18).color(color(bar_col)),
                ]
                .height(Length::Fixed(lh28))
                .align_y(Alignment::Center);
                roster_col = roster_col.push(row_el);
            }
            RosterRow::Member(m) => {
                let done_alpha = if m.state == MemberState::Done { 0.55 } else { 1.0 };
                let base_state_col = swarm_state_color(m, ctx.theme);
                let glyph_alpha = if m.state == MemberState::Working && !m.stale {
                    0.45 + 0.55 * busy_dot_alpha(ctx.anim, true)
                } else {
                    done_alpha
                };
                let glyph_col = base_state_col.alpha(base_state_col.a * glyph_alpha);
                let name_col = {
                    let c = swarm_name_color(&m.name, &m.role, ctx.theme);
                    c.alpha(c.a * done_alpha)
                };
                let task_col = {
                    let c = ctx.theme.text_dim();
                    c.alpha(c.a * done_alpha)
                };
                let now_col = {
                    let c = if m.state == MemberState::Working {
                        ctx.theme.foreground
                    } else {
                        ctx.theme.text_dim()
                    };
                    c.alpha(c.a * done_alpha)
                };
                let age_col = {
                    let c = if m.stale { ctx.theme.yellow } else { ctx.theme.text_faint() };
                    c.alpha(c.a * done_alpha)
                };

                let name_shown = elide_right(&m.name, (col_name - md).max(20.0), f18);
                let task_shown = elide_right(&swarm_text(&m.task, ctx.privacy), (col_task - md).max(20.0), f18);
                let now_raw = format!(
                    "{}{}",
                    if m.tag.is_empty() { String::new() } else { format!("[{}] ", m.tag) },
                    swarm_text(&m.now, ctx.privacy)
                );
                let now_shown = elide_right(&now_raw, col_now, f18);
                let age_shown = m.active_at.map_or_else(String::new, |t| format_ago(t, ctx.now_ms));

                let glyph_el: Element<'a, Msg> = if !m.stale && m.state == MemberState::Review {
                    container(review_glyph_dot(glyph_col, fs))
                        .padding(Padding { left: (1.0 * fs).round(), ..Padding::ZERO })
                        .width(Length::Fixed(col_glyph))
                        .height(Length::Fixed(lh28))
                        .align_y(Alignment::Center)
                        .into()
                } else {
                    container(
                        text(swarm_glyph(m))
                            .font(MONO)
                            .size(swarm_glyph_size(m, f18))
                            .wrapping(text::Wrapping::None)
                            .color(color(glyph_col)),
                    )
                    .width(Length::Fixed(col_glyph))
                    .height(Length::Fixed(lh28))
                    .align_y(Alignment::Center)
                    .into()
                };
                let m_row = container(
                    row![
                        glyph_el,
                        container(
                            text(name_shown)
                                .font(MONO_BOLD)
                                .size(f18)
                                .wrapping(text::Wrapping::None)
                                .color(color(name_col)),
                        )
                        .width(Length::Fixed(col_name)),
                        container(
                            text(task_shown)
                                .font(MONO)
                                .size(f18)
                                .wrapping(text::Wrapping::None)
                                .color(color(task_col)),
                        )
                        .width(Length::Fixed(col_task)),
                        container(
                            text(now_shown)
                                .font(MONO)
                                .size(f18)
                                .wrapping(text::Wrapping::None)
                                .color(color(now_col)),
                        )
                        .width(Length::Fill),
                        container(
                            text(age_shown)
                                .font(MONO)
                                .size(f15)
                                .wrapping(text::Wrapping::None)
                                .color(color(age_col))
                                .align_x(iced::alignment::Horizontal::Right),
                        )
                        .width(Length::Fixed(col_age))
                        .align_x(Alignment::End),
                    ]
                    .height(Length::Fixed(lh28))
                    .align_y(Alignment::Center),
                )
                .width(Length::Fixed(roster_w))
                .height(Length::Fixed(lh28))
                .clip(true);

                let detail = member_hover_detail(m, ctx.privacy);
                let sid = swarm.id.clone();
                let src = HoverSource::Member(m.name.clone());
                let interactive_row = mouse_area(m_row)
                    .on_enter(Msg::EnterHover {
                        swarm_id: sid.clone(),
                        source: src.clone(),
                        detail,
                    })
                    .on_exit(Msg::ClearHover {
                        swarm_id: sid.clone(),
                        clear: HoverClear::Exact(src),
                    })
                    .on_press(Msg::Focus { swarm_id: sid.clone() })
                    .on_right_press(Msg::Inspect { swarm_id: sid });
                roster_col = roster_col.push(interactive_row);
            }
        }
    }

    if !idle_str.is_empty() {
        let shown = elide_right(&idle_str, roster_w, f15);
        roster_col = roster_col.push(
            container(text(shown).font(MONO).size(f15).color(color(ctx.theme.text_faint())))
                .height(Length::Fixed(lh22))
                .align_y(Alignment::Center),
        );
    }

    // Posts pane (or hovered detail text).
    // Wrapped in a persistent outer `mouse_area` with a stable fixed height so
    // swapping the inner feed to the detail view never drops `on_exit` or
    // shrinks the container out from under the cursor.
    let used_roster_h = layout.rows.len() as f32 * lh28 + if idle_str.is_empty() { 0.0 } else { lh22 };
    let posts_avail_h = if single {
        (cap_body_h - roster_top).max(6.0 * lh22)
    } else {
        (cap_body_h - roster_top - used_roster_h - sm).max(3.0 * lh22)
    };
    let max_posts = ((posts_avail_h / lh22).floor() as usize).clamp(3, 12);
    let feed_rows = swarm.posts.len().min(max_posts);

    let hovered_for_this = visible_hover_detail(ui, swarm, ctx.privacy);
    let posts_h = posts_pane_height(single, feed_rows, used_roster_h, lh22, hovered_for_this.is_some());

    let posts_inner: Element<'a, Msg> = if let Some(detail) = hovered_for_this {
        text(detail)
            .font(MONO)
            .size(f15)
            .color(color(ctx.theme.foreground))
            .into()
    } else {
        let mut pcol = column![].spacing(0.0).width(Length::Fixed(posts_w));
        for p in swarm.posts.iter().take(max_posts) {
            let hhmm = p.ts.map_or_else(String::new, format_hhmm);
            let meta = if hhmm.is_empty() {
                format!("#{}", p.seq)
            } else {
                format!("#{} {hhmm}", p.seq)
            };
            let meta_w = meta.chars().count() as f32 * f15 * ADVANCE_EM;

            let who_max = (260.0 * fs).round().min(posts_w * 0.28);
            let who_shown = elide_right(&p.agent, who_max, f15);
            let who_w = who_shown.chars().count() as f32 * f15 * ADVANCE_EM;
            let who_col = swarm_name_color(
                &p.agent,
                if p.agent == "coordinator" { "coordinator" } else { "" },
                ctx.theme,
            );

            let to_raw = if p.to.is_empty() { String::new() } else { format!("→ {}", p.to) };
            let to_max = (220.0 * fs).round().min(posts_w * 0.22);
            let to_shown = elide_right(&to_raw, to_max, f15);
            let to_w = to_shown.chars().count() as f32 * f15 * ADVANCE_EM;

            let tag_str = if p.tag.is_empty() { String::new() } else { format!("[{}]", p.tag) };
            let tag_w = tag_str.chars().count() as f32 * f15 * ADVANCE_EM;

            let mut consumed = meta_w + sm + who_w;
            if !to_shown.is_empty() {
                consumed += sm + to_w;
            }
            if !tag_str.is_empty() {
                consumed += sm + tag_w;
            }
            let msg_w = (posts_w - consumed - sm - f15 * ADVANCE_EM).max(20.0);
            let msg_shown = elide_right(&swarm_text(&p.text, ctx.privacy), msg_w, f15);

            let mut prow = row![
                text(meta).font(MONO).size(f15).wrapping(text::Wrapping::None).color(color(ctx.theme.text_faint())),
                text(who_shown).font(MONO_BOLD).size(f15).wrapping(text::Wrapping::None).color(color(who_col)),
            ]
            .spacing(sm)
            .height(Length::Fixed(lh22))
            .align_y(Alignment::Center);
            if !to_shown.is_empty() {
                prow = prow.push(
                    text(to_shown)
                        .font(MONO)
                        .size(f15)
                        .wrapping(text::Wrapping::None)
                        .color(color(ctx.theme.text_dim())),
                );
            }
            if !tag_str.is_empty() {
                prow = prow.push(
                    text(tag_str)
                        .font(MONO)
                        .size(f15)
                        .wrapping(text::Wrapping::None)
                        .color(color(swarm_tag_color(&p.tag, ctx.theme))),
                );
            }
            if !msg_shown.is_empty() {
                prow = prow.push(
                    text(msg_shown)
                        .font(MONO)
                        .size(f15)
                        .wrapping(text::Wrapping::None)
                        .color(color(ctx.theme.text_dim())),
                );
            }

            let detail = post_hover_detail(p, ctx.privacy);
            let sid = swarm.id.clone();
            let post_el = mouse_area(
                container(prow)
                    .width(Length::Fixed(posts_w))
                    .height(Length::Fixed(lh22))
                    .clip(true),
            )
            .on_enter(Msg::EnterHover {
                swarm_id: sid.clone(),
                source: HoverSource::Post(p.seq),
                detail,
            })
            .on_press(Msg::Focus { swarm_id: sid.clone() })
            .on_right_press(Msg::Inspect { swarm_id: sid });
            pcol = pcol.push(post_el);
        }
        pcol.into()
    };

    let posts_sid = swarm.id.clone();
    let posts_pane: Element<'a, Msg> = mouse_area(
        container(posts_inner)
            .width(Length::Fixed(posts_w))
            .height(Length::Fixed(posts_h))
            .clip(true),
    )
    .on_exit(Msg::ClearHover { swarm_id: posts_sid.clone(), clear: HoverClear::AnyPost })
    .on_press(Msg::Focus { swarm_id: posts_sid.clone() })
    .on_right_press(Msg::Inspect { swarm_id: posts_sid })
    .into();

    let est_panel_h = if single {
        roster_top + used_roster_h.max(posts_h)
    } else {
        roster_top + used_roster_h + sm + posts_h
    };

    let content: Element<'a, Msg> = if single {
        let single_div_h = used_roster_h.max(posts_h).max(60.0);
        row![roster_col, v_divider(ctx.theme, Length::Fixed(single_div_h)), posts_pane]
            .spacing(ctx.sp(spacing::LG))
            .into()
    } else {
        column![roster_col, posts_pane].spacing(sm).into()
    };

    let panel = column![header, goal_el, content]
        .spacing(0.0)
        .width(Length::Fixed(panel_w));

    let has_session = swarm.session_pid.is_some();
    let sid = swarm.id.clone();
    let mut area = mouse_area(container(panel).width(Length::Fixed(panel_w)).clip(true))
        .on_press(Msg::Focus { swarm_id: sid.clone() })
        .on_right_press(Msg::Inspect { swarm_id: sid.clone() })
        .on_exit(Msg::ClearHover { swarm_id: sid, clear: HoverClear::Panel });
    if has_session {
        area = area.interaction(mouse::Interaction::Pointer);
    }
    (est_panel_h, area.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::swarm::{SwarmBrief, SwarmCounts};

    fn member(name: &str, role: &str, state: MemberState, thread: &str) -> SwarmMember {
        SwarmMember {
            name: name.into(),
            role: role.into(),
            thread: thread.into(),
            state,
            task: format!("task for {name}"),
            now: format!("working on {name}"),
            ..Default::default()
        }
    }

    #[test]
    fn swarm_rows_drops_thread_headers_then_folds_lowest_priority_keeping_coordinator() {
        let swarm = Swarm {
            id: "s1".into(),
            title: "Rewrite".into(),
            threads: vec![
                SwarmThread { id: "t1".into(), title: "Core".into(), total: 2, done: 1 },
                SwarmThread { id: "t2".into(), title: "UI".into(), total: 2, done: 0 },
            ],
            members: vec![
                member("coordinator", "coordinator", MemberState::Waiting, ""),
                member("done-1", "worker", MemberState::Done, "t1"),
                member("work-1", "worker", MemberState::Working, "t1"),
                member("err-1", "worker", MemberState::Error, "t2"),
                member("rev-1", "worker", MemberState::Review, "t2"),
            ],
            ..Default::default()
        };

        // Generous budget keeps both thread headers + all 5 members = 7 rows
        let full = swarm_rows(&swarm, 10);
        assert_eq!(full.rows.len(), 7);
        assert!(full.folded.is_empty());

        // Budget 5 drops headers first, keeps all 5 members
        let no_hdr = swarm_rows(&swarm, 5);
        assert_eq!(no_hdr.rows.len(), 5);
        assert!(no_hdr.rows.iter().all(|r| matches!(r, RosterRow::Member(_))));
        assert!(no_hdr.folded.is_empty());

        // Budget 3 folds done-1 (rank 10), then rev-1 (rank 60); keeps coordinator, work-1, err-1
        let tight = swarm_rows(&swarm, 3);
        assert_eq!(tight.rows.len(), 3);
        assert_eq!(tight.folded, ["done-1", "rev-1"]);
        let kept: Vec<&str> = tight
            .rows
            .iter()
            .filter_map(|r| match r {
                RosterRow::Member(m) => Some(m.name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(kept, ["coordinator", "work-1", "err-1"]);
    }

    #[test]
    fn swarm_bar_and_counts_and_header_hint_formatting() {
        assert_eq!(swarm_bar(3, 5), "▰▰▰▱▱ 3/5");
        assert_eq!(swarm_bar(15, 20), "▰▰▰▰▰▰▰▰▱▱ 15/20");
        assert_eq!(swarm_bar(0, 0), " 0/0");

        let s = Swarm {
            id: "s1".into(),
            title: "Run r967".into(),
            counts: SwarmCounts { tasks: 7, done: 3, working: 3, review: 1, ..Default::default() },
            last_activity_at: Some(1_000_000),
            posts: vec![SwarmPost { seq: 12, ts: Some(1_000_000), agent: "coordinator".into(), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(
            swarm_counts_text(&s, 1_014_000),
            "3/7 done · 3 working · 1 review · last post 14s"
        );

        let board = SwarmBoardState {
            live: vec![s],
            more: vec![SwarmBrief { title: "Extra".into(), working: 2 }],
        };
        assert_eq!(
            swarm_header_hint(&board, 1),
            "1 swarm · 3 working · 1 in review · +1 session · +1 more: Extra · 2 working · left focus · right inspect"
        );
    }

    #[test]
    fn swarm_glyph_colors_and_name_hash_reserve_status_colors() {
        let theme = OmarchyTheme::default();
        let mut m = member("ui-cards", "worker", MemberState::Working, "");
        assert_eq!(swarm_glyph(&m), "●");
        assert_eq!(swarm_state_color(&m, &theme), theme.green);

        m.stale = true;
        assert_eq!(swarm_glyph(&m), "●");
        assert_eq!(swarm_state_color(&m, &theme), theme.yellow);

        assert_eq!(swarm_name_color("coordinator", "coordinator", &theme), theme.foreground);
        let worker_col = swarm_name_color("ui-cards", "worker", &theme);
        assert_ne!(worker_col, theme.green);
        assert_ne!(worker_col, theme.yellow);
        assert_ne!(worker_col, theme.red);
        assert_eq!(swarm_tag_color("done", &theme), theme.green);
        assert_eq!(swarm_tag_color("stall", &theme), theme.red);
        assert_eq!(swarm_tag_color("published", &theme), theme.cyan);
    }

    #[test]
    fn idle_retired_and_privacy_masking() {
        assert_eq!(
            idle_retired_line(&["a", "b"], &["x".into()]),
            "idle (2): a, b   retired (1): x"
        );
        assert_eq!(idle_retired_line(&[], &["x".into(), "y".into()]), "retired (2): x, y");
        assert_eq!(idle_retired_line(&[], &[]), "");

        let m = member("lane-r967", "worker", MemberState::Working, "");
        let masked = member_hover_detail(&m, true);
        assert!(masked.contains("lane-r967 · working"));
        assert!(!masked.contains("task for lane-r967"));
        assert!(!masked.contains("working on lane-r967"));
    }

    #[test]
    fn swarm_is_active_and_update_focus_inspect_hover() {
        use std::time::Instant;
        use infomarchy_core::{DashboardSettings, Snapshot};

        let mut snap = Snapshot::default();
        snap.ai.swarms.live.push(Swarm {
            id: "sw-1".into(),
            title: "Rewrite".into(),
            session_pid: Some(420),
            ..Default::default()
        });
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let ctx = ViewCtx {
            snapshot: &snap,
            settings: &settings,
            theme: &theme,
            privacy: false,
            keyboard_available: true,
            now_ms: 1000,
            anim: Instant::now(),
            width: 1900.0,
            project_filter: None,
            selected_pid: None,
        };
        assert!(is_active(&ctx));

        let mut settings_off = settings.clone();
        settings_off.sections.insert("sessions".into(), false);
        let ctx_off = ViewCtx { settings: &settings_off, ..ctx };
        assert!(!is_active(&ctx_off));

        let mut ui = SwarmUi::default();
        let mut inspector = InspectorUi::default();
        assert_eq!(
            update(&mut ui, &mut inspector, Msg::Focus { swarm_id: "sw-1".into() }, &ctx),
            Effect::Action(ActionRequest::FocusSwarm { swarm_id: "sw-1".into(), pid: Some(420) })
        );
        update(&mut ui, &mut inspector, Msg::Inspect { swarm_id: "sw-1".into() }, &ctx);
        assert_eq!(inspector.open, Some(420));
        update(
            &mut ui,
            &mut inspector,
            Msg::HoverDetail { swarm_id: "sw-1".into(), detail: Some("detail".into()) },
            &ctx,
        );
        assert_eq!(ui.hovered_detail, Some(("sw-1".into(), "detail".into())));
        update(&mut ui, &mut inspector, Msg::HoverDetail { swarm_id: "sw-1".into(), detail: None }, &ctx);
        assert!(ui.hovered_detail.is_none());
    }

    #[test]
    fn post_hover_restores_feed_on_posts_exit_and_never_clobbers_member_jump() {
        use std::time::Instant;
        use infomarchy_core::{DashboardSettings, Snapshot};

        let snap = Snapshot::default();
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let ctx = ViewCtx {
            snapshot: &snap,
            settings: &settings,
            theme: &theme,
            privacy: false,
            keyboard_available: true,
            now_ms: 1000,
            anim: Instant::now(),
            width: 1900.0,
            project_filter: None,
            selected_pid: None,
        };
        let mut ui = SwarmUi::default();
        let mut inspector = InspectorUi::default();

        // 1. Hovering a post activates post detail; leaving the persistent posts
        //    container fires ClearHover(AnyPost) and restores the feed cleanly.
        update(
            &mut ui,
            &mut inspector,
            Msg::EnterHover {
                swarm_id: "sw-1".into(),
                source: HoverSource::Post(48),
                detail: "#48 coordinator".into(),
            },
            &ctx,
        );
        assert_eq!(ui.hovered_detail.as_ref().map(|(_, d)| d.as_str()), Some("#48 coordinator"));
        update(
            &mut ui,
            &mut inspector,
            Msg::ClearHover { swarm_id: "sw-1".into(), clear: HoverClear::AnyPost },
            &ctx,
        );
        assert!(ui.hovered_detail.is_none(), "leaving posts container must clear post hover");

        // 2. Jumping directly from a post to a roster member (member enter runs
        //    before posts exit in sibling order) must NOT clobber the member detail.
        update(
            &mut ui,
            &mut inspector,
            Msg::EnterHover {
                swarm_id: "sw-1".into(),
                source: HoverSource::Post(48),
                detail: "#48 post".into(),
            },
            &ctx,
        );
        update(
            &mut ui,
            &mut inspector,
            Msg::EnterHover {
                swarm_id: "sw-1".into(),
                source: HoverSource::Member("ui-cards".into()),
                detail: "ui-cards detail".into(),
            },
            &ctx,
        );
        update(
            &mut ui,
            &mut inspector,
            Msg::ClearHover { swarm_id: "sw-1".into(), clear: HoverClear::AnyPost },
            &ctx,
        );
        assert_eq!(
            ui.hovered_detail.as_ref().map(|(_, d)| d.as_str()),
            Some("ui-cards detail"),
            "posts exit must not clobber newly hovered member"
        );

        // 3. Stale member A exit does not clobber member B; panel exit clears all.
        update(
            &mut ui,
            &mut inspector,
            Msg::EnterHover {
                swarm_id: "sw-1".into(),
                source: HoverSource::Member("actions".into()),
                detail: "actions detail".into(),
            },
            &ctx,
        );
        update(
            &mut ui,
            &mut inspector,
            Msg::ClearHover {
                swarm_id: "sw-1".into(),
                clear: HoverClear::Exact(HoverSource::Member("ui-cards".into())),
            },
            &ctx,
        );
        assert_eq!(ui.hovered_detail.as_ref().map(|(_, d)| d.as_str()), Some("actions detail"));
        update(
            &mut ui,
            &mut inspector,
            Msg::ClearHover { swarm_id: "sw-1".into(), clear: HoverClear::Panel },
            &ctx,
        );
        assert!(ui.hovered_detail.is_none());

        // 4. Posts pane height is invariant when switching from feed to detail
        //    so the box never shrinks out from under the pointer.
        assert_eq!(
            posts_pane_height(false, 4, 200.0, 22.0, false),
            posts_pane_height(false, 4, 200.0, 22.0, true)
        );
    }

    #[test]
    fn header_texts_preserve_last_post_on_portrait_and_privacy_masks_stale_hover() {
        // Portrait DP-1 (1440px -> panel_w ~479px): both long and normal counts keep `last post` visible and fit single line
        let long_counts = "20/27 done · 5 working · 2 review · last post 1m";
        let (t, c) = fit_header_texts("Gemini + Colab Blitz Wave 2: r982-r987", long_counts, false, 479.0, 22.0, 15.0, 6.0);
        let used = t.chars().count() as f32 * 22.0 * ADVANCE_EM
            + 6.0
            + c.chars().count() as f32 * 15.0 * ADVANCE_EM;
        assert!(used <= 479.0, "header width {used} exceeded portrait panel_w 479.0: title={t:?} counts={c:?}");
        assert!(c.contains("last post 1m"), "portrait counts must preserve last post, got {c:?}");

        let short_counts = "27/32 done · 5 working · last post 2m";
        let (_, c_short) = fit_header_texts("Wave 3 (PMUS 5m & Scale)", short_counts, false, 479.0, 22.0, 15.0, 6.0);
        assert_eq!(c_short, short_counts);

        // Wide 2560px desk (panel_w ~950px): full counts preserved without elision
        let (_, c_wide) = fit_header_texts("Rewrite Infomarchy dashboard in Rust", long_counts, false, 950.0, 22.0, 15.0, 6.0);
        assert_eq!(c_wide, long_counts);

        // Privacy defense-in-depth: even if hover state was populated BEFORE privacy turned on,
        // `visible_hover_detail` never leaks unmasked post text or task/now text.
        let swarm = Swarm {
            id: "sw-1".into(),
            members: vec![member("lane-r989", "worker", MemberState::Working, "")],
            posts: vec![SwarmPost {
                seq: 84,
                agent: "coordinator".into(),
                to: "vault-sync-2".into(),
                tag: "ready".into(),
                text: "SUPER SECRET PRIVATE MESSAGE".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let ui_post = SwarmUi {
            expanded: None,
            hovered_detail: Some(("sw-1".into(), post_hover_detail(&swarm.posts[0], false))),
            hovered_source: Some(("sw-1".into(), HoverSource::Post(84))),
        };
        assert!(visible_hover_detail(&ui_post, &swarm, false).unwrap().contains("SUPER SECRET"));
        let masked_post = visible_hover_detail(&ui_post, &swarm, true).unwrap();
        assert!(!masked_post.contains("SUPER SECRET"), "privacy must mask post hover text: {masked_post:?}");
        assert!(masked_post.contains("#84 coordinator"));

        // Untyped legacy hover detail is completely suppressed under privacy
        let ui_legacy = SwarmUi {
            expanded: None,
            hovered_detail: Some(("sw-1".into(), "RAW SECRET".into())),
            hovered_source: None,
        };
        assert!(visible_hover_detail(&ui_legacy, &swarm, true).is_none());
    }

    #[test]
    fn real_iced_widget_tree_post_hover_enter_and_exit_restores_feed() {
        use std::time::Instant;
        use iced::advanced::clipboard;
        use iced::advanced::layout::{Layout, Limits};
        use iced::advanced::renderer::Headless;
        use iced::advanced::widget::Tree;
        use iced::advanced::Shell;
        use iced::{Event, Pixels, Point, Rectangle, Size};
        use infomarchy_core::swarm::SwarmCounts;
        use infomarchy_core::{DashboardSettings, Snapshot};

        let renderer: iced::Renderer = futures::executor::block_on(
            <iced::Renderer as Headless>::new(MONO, Pixels(12.0), Some("tiny-skia")),
        )
        .expect("tiny-skia headless renderer");

        let now = 1_700_000_000_000i64;
        let mut snap = Snapshot { ts: now, ..Default::default() };
        snap.ai.swarms.live.push(Swarm {
            id: "sw-1".into(),
            title: "Rewrite Infomarchy".into(),
            goal: "Standalone rewrite".into(),
            counts: SwarmCounts { tasks: 4, done: 1, working: 2, review: 1, ..Default::default() },
            last_activity_at: Some(now - 5_000),
            members: vec![
                member("coordinator", "coordinator", MemberState::Waiting, ""),
                member("ui-cards", "worker", MemberState::Working, ""),
            ],
            posts: vec![
                SwarmPost { seq: 48, ts: Some(now - 5_000), agent: "coordinator".into(), to: "ui-cards".into(), tag: "ready".into(), text: "Fix post hover".into() },
                SwarmPost { seq: 47, ts: Some(now - 10_000), agent: "ui-cards".into(), to: "coordinator".into(), tag: "done".into(), text: "Built cards".into() },
                SwarmPost { seq: 46, ts: Some(now - 20_000), agent: "architect".into(), to: "all".into(), tag: "done".into(), text: "Committed".into() },
            ],
            ..Default::default()
        });
        snap.ai.swarms.live.push(Swarm { id: "sw-2".into(), ..snap.ai.swarms.live[0].clone() });

        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let ctx = ViewCtx {
            snapshot: &snap,
            settings: &settings,
            theme: &theme,
            privacy: false,
            keyboard_available: true,
            now_ms: now,
            anim: Instant::now(),
            width: 1920.0,
            project_filter: None,
            selected_pid: None,
        };
        let viewport = Rectangle::with_size(Size::new(1920.0, 600.0));
        let limits = Limits::new(Size::ZERO, viewport.size());
        let mut clipboard = clipboard::Null;
        let mut ui = SwarmUi::default();
        let mut inspector = InspectorUi::default();

        // Build initial widget tree and locate a point over post #48 in panel 1.
        let mut tree = Tree::empty();
        let mut entered_post = false;
        let mut post_pos = Point::ORIGIN;
        let mut enter_msgs = Vec::new();
        {
            let mut el = view(&ui, ctx);
            tree.diff(&el);
            let node = el.as_widget_mut().layout(&mut tree, &renderer, &limits);
            for y in (120..320).step_by(8) {
                let pos = Point::new(120.0, y as f32);
                let mut msgs = Vec::new();
                let mut shell = Shell::new(&mut msgs);
                el.as_widget_mut().update(
                    &mut tree,
                    &Event::Mouse(mouse::Event::CursorMoved { position: pos }),
                    Layout::new(&node),
                    mouse::Cursor::Available(pos),
                    &renderer,
                    &mut clipboard,
                    &mut shell,
                    &viewport,
                );
                for m in msgs {
                    if matches!(m, Msg::EnterHover { source: HoverSource::Post(_), .. }) {
                        entered_post = true;
                        post_pos = pos;
                    }
                    enter_msgs.push(m);
                }
                if entered_post {
                    break;
                }
            }
        }
        for m in enter_msgs {
            update(&mut ui, &mut inspector, m, &ctx);
        }
        assert!(entered_post, "cursor scan should hit a post row in panel 1");
        assert!(ui.hovered_detail.is_some(), "hovering post must display detail");

        // Re-render into the SAME tree (diffing switches inner feed -> detail view).
        let mut msgs_in = Vec::new();
        let mut msgs_out = Vec::new();
        {
            let mut el2 = view(&ui, ctx);
            tree.diff(&el2);
            let node2 = el2.as_widget_mut().layout(&mut tree, &renderer, &limits);

            // Moving slightly inside the same posts pane keeps detail visible (no flicker).
            let still_inside = Point::new(post_pos.x + 12.0, post_pos.y);
            let mut shell_in = Shell::new(&mut msgs_in);
            el2.as_widget_mut().update(
                &mut tree,
                &Event::Mouse(mouse::Event::CursorMoved { position: still_inside }),
                Layout::new(&node2),
                mouse::Cursor::Available(still_inside),
                &renderer,
                &mut clipboard,
                &mut shell_in,
                &viewport,
            );

            // Moving outside the posts pane must fire on_exit and restore the feed!
            let outside = Point::new(120.0, 560.0);
            let mut shell_out = Shell::new(&mut msgs_out);
            el2.as_widget_mut().update(
                &mut tree,
                &Event::Mouse(mouse::Event::CursorMoved { position: outside }),
                Layout::new(&node2),
                mouse::Cursor::Available(outside),
                &renderer,
                &mut clipboard,
                &mut shell_out,
                &viewport,
            );
        }
        for m in msgs_in {
            update(&mut ui, &mut inspector, m, &ctx);
        }
        assert!(ui.hovered_detail.is_some(), "moving inside posts pane must keep detail open");
        assert!(
            msgs_out.iter().any(|m| matches!(m, Msg::ClearHover { .. })),
            "leaving posts pane must publish ClearHover, got {msgs_out:?}"
        );
        for m in msgs_out {
            update(&mut ui, &mut inspector, m, &ctx);
        }
        assert!(ui.hovered_detail.is_none(), "post feed must be restored after cursor leaves");
    }
}
