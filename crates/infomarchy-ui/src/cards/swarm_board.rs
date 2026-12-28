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

use iced::widget::{column, container, mouse_area, row, space, text};
use iced::{mouse, Alignment, Element, Length};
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

#[derive(Debug, Default, Clone)]
pub struct SwarmUi {
    /// Kept for API compatibility with initial stub.
    pub expanded: Option<String>,
    /// `(swarm_id, detail_text)` shown in place of that panel's post feed while hovering.
    pub hovered_detail: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Focus { swarm_id: String },
    Inspect { swarm_id: String },
    HoverDetail { swarm_id: String, detail: Option<String> },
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
                Some(text) => ui.hovered_detail = Some((swarm_id, text)),
                None => {
                    if ui.hovered_detail.as_ref().is_some_and(|(id, _)| id == &swarm_id) {
                        ui.hovered_detail = None;
                    }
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
    let counts_str = swarm_counts_text(swarm, ctx.now_ms);
    let counts_w = counts_str.chars().count() as f32 * f15 * ADVANCE_EM;
    let stalled_w = if swarm.stalled { "STALLED".len() as f32 * f15 * ADVANCE_EM + md } else { 0.0 };
    let title_w = (panel_w - counts_w - stalled_w - md).max(60.0);
    let title_str = elide_right(&swarm.title, title_w, f22);

    let mut header = row![
        text(title_str)
            .font(MONO_BOLD)
            .size(f22)
            .color(color(ctx.theme.foreground)),
        space::horizontal(),
    ]
    .spacing(md)
    .align_y(Alignment::Center)
    .height(Length::Fixed(lh32));
    if swarm.stalled {
        header = header.push(text("STALLED").font(MONO_BOLD).size(f15).color(color(ctx.theme.red)));
    }
    header = header.push(text(counts_str).font(MONO).size(f15).color(color(ctx.theme.text_dim())));

    // Goal subtitle line (f15 dim, blanked under privacy)
    let goal_shown = elide_right(&swarm_text(&swarm.goal, ctx.privacy), panel_w, f15);
    let goal_el = container(text(goal_shown).font(MONO).size(f15).color(color(ctx.theme.text_dim())))
        .height(Length::Fixed(lh22))
        .align_y(Alignment::Center);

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

                let m_row = row![
                    container(text(swarm_glyph(m)).font(MONO).size(f18).color(color(glyph_col)))
                        .width(Length::Fixed(col_glyph)),
                    container(text(name_shown).font(MONO_BOLD).size(f18).color(color(name_col)))
                        .width(Length::Fixed(col_name)),
                    container(text(task_shown).font(MONO).size(f18).color(color(task_col)))
                        .width(Length::Fixed(col_task)),
                    container(text(now_shown).font(MONO).size(f18).color(color(now_col)))
                        .width(Length::Fill),
                    container(
                        text(age_shown)
                            .font(MONO)
                            .size(f15)
                            .color(color(age_col))
                            .align_x(iced::alignment::Horizontal::Right),
                    )
                    .width(Length::Fixed(col_age))
                    .align_x(Alignment::End),
                ]
                .height(Length::Fixed(lh28))
                .align_y(Alignment::Center);

                let detail = member_hover_detail(m, ctx.privacy);
                let sid = swarm.id.clone();
                let interactive_row = mouse_area(m_row)
                    .on_enter(Msg::HoverDetail { swarm_id: sid.clone(), detail: Some(detail) })
                    .on_exit(Msg::HoverDetail { swarm_id: sid.clone(), detail: None })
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

    // Posts pane (or hovered detail text)
    let used_roster_h = layout.rows.len() as f32 * lh28 + if idle_str.is_empty() { 0.0 } else { lh22 };
    let posts_avail_h = if single {
        (cap_body_h - roster_top).max(6.0 * lh22)
    } else {
        (cap_body_h - roster_top - used_roster_h - sm).max(3.0 * lh22)
    };
    let max_posts = ((posts_avail_h / lh22).floor() as usize).clamp(3, 12);

    let hovered_for_this = ui
        .hovered_detail
        .as_ref()
        .and_then(|(id, detail)| (id == &swarm.id).then_some(detail.as_str()));

    let posts_pane: Element<'a, Msg> = if let Some(detail) = hovered_for_this {
        container(
            text(detail.to_owned())
                .font(MONO)
                .size(f15)
                .color(color(ctx.theme.foreground)),
        )
        .width(Length::Fixed(posts_w))
        .clip(true)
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
                text(meta).font(MONO).size(f15).color(color(ctx.theme.text_faint())),
                text(who_shown).font(MONO_BOLD).size(f15).color(color(who_col)),
            ]
            .spacing(sm)
            .height(Length::Fixed(lh22))
            .align_y(Alignment::Center);
            if !to_shown.is_empty() {
                prow = prow.push(text(to_shown).font(MONO).size(f15).color(color(ctx.theme.text_dim())));
            }
            if !tag_str.is_empty() {
                prow = prow.push(
                    text(tag_str).font(MONO).size(f15).color(color(swarm_tag_color(&p.tag, ctx.theme))),
                );
            }
            if !msg_shown.is_empty() {
                prow = prow.push(text(msg_shown).font(MONO).size(f15).color(color(ctx.theme.text_dim())));
            }

            let detail = post_hover_detail(p, ctx.privacy);
            let sid = swarm.id.clone();
            let post_el = mouse_area(prow)
                .on_enter(Msg::HoverDetail { swarm_id: sid.clone(), detail: Some(detail) })
                .on_exit(Msg::HoverDetail { swarm_id: sid.clone(), detail: None })
                .on_press(Msg::Focus { swarm_id: sid.clone() })
                .on_right_press(Msg::Inspect { swarm_id: sid });
            pcol = pcol.push(post_el);
        }
        pcol.into()
    };

    let shown_posts = if hovered_for_this.is_some() { 3 } else { swarm.posts.len().min(max_posts) };
    let posts_h = (shown_posts as f32 * lh22).max(if single { used_roster_h } else { 0.0 });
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
        .on_right_press(Msg::Inspect { swarm_id: sid });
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
}
