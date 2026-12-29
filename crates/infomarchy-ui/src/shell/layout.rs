//! Frame layout (UI_SPEC §4):
//! * Outer margins: top `40*fs + gap` (Desk) or `10*fs + gap` (Overlay);
//!   left `2*gap + hymission_reservation`; right/bottom `2*gap`.
//! * Top module strip (`strip::view`)
//! * LEFT column (~75 %): SWARM BOARD ⟂ LIVE AI SESSIONS, Ops row (`opsOrder`:
//!   WHAT CHANGED / NEXT ACTIONS / PROJECT HEALTH with breathing glow + drag
//!   reorder), 3-up Heatmap grid (ACTIVITY / GITHUB / GITEA, with 3-in-2 span
//!   parity), RECENT TASKS, PROCESSES · BTOP + NVTOP.
//! * RIGHT column (fixed `clamp(0.28·W, 300, 560)`): `rightOrder` (`usage`,
//!   `localAi`, `machine`, `upstairs`, `media`) with vertical drag reorder,
//!   optional `lanes` extension, and bottom footer/ABOUT row.
//! * Graceful narrow-output degradation (`W < 900`, e.g. 640×480 DP-2): stack
//!   right column under left column inside a scrollable container.
//!
//! Owned by **ui-shell**.

use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::{column, container, row, scrollable, space};
use iced::{Element, Length, Padding};
use infomarchy_core::theme::spacing;
use infomarchy_core::{AiSession, DashboardSettings, RepoHealth, Snapshot};

use super::{strip, style, App, Message};
use crate::charts::heatmap::Which;
use crate::common::ViewCtx;
use crate::widgets::{drag_reorder, DragAxis};
use crate::{cards, charts};

/// Measured layout geometry exposed over `IpcCommand::Geometry` (`InfoView.geometryReport`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LayoutGeometry {
    pub view_width: f32,
    pub view_height: f32,
    pub left_width: f32,
    pub right_width: f32,
    pub heat_columns: usize,
    pub stacked_narrow: bool,
}

/// Right column width for a surface of width `w` (`clamp(0.28 * w, 300, 560)`).
pub fn right_column_width(w: f32) -> f32 {
    (0.28 * w).clamp(300.0, 560.0).round()
}

/// Heatmap grid columns (`heatmap-layout.test.ts`: 2800→3, 1300→2, 900→1, 1300@1.5→1).
pub fn heat_columns(w: f32, gap: f32, fs: f32, enabled: usize) -> usize {
    if enabled == 0 {
        return 1;
    }
    let per = 540.0 * fs + gap;
    (((w + gap) / per).floor() as usize).min(enabled).max(1)
}

/// Arrange enabled heatmaps into rows matching `InfoView.qml` L2248:
/// when all 3 heatmaps are enabled and `cols == 2`, ACTIVITY spans full width
/// on row 1 while GITHUB and GITEA sit side by side on row 2.
pub fn heatmap_rows(heats: &[Which], cols: usize) -> Vec<Vec<Which>> {
    if heats.is_empty() {
        return Vec::new();
    }
    if heats.len() == 3 && cols == 2 && heats[0] == Which::Activity {
        return vec![vec![heats[0]], vec![heats[1], heats[2]]];
    }
    heats.chunks(cols.max(1)).map(|c| c.to_vec()).collect()
}

/// Find the adjacent **enabled** index in `order` when moving `id` by `delta`
/// (`-1` or `+1`), skipping disabled cards (`InfoSettings.adjacentEnabledIndex`).
pub fn adjacent_enabled_index(
    order: &[String],
    from: usize,
    delta: i32,
    is_enabled: impl Fn(&str) -> bool,
) -> usize {
    let step: isize = if delta < 0 { -1 } else if delta > 0 { 1 } else { return from };
    if from >= order.len() {
        return from;
    }
    let mut idx = from as isize + step;
    while idx >= 0 && (idx as usize) < order.len() {
        if is_enabled(&order[idx as usize]) {
            return idx as usize;
        }
        idx += step;
    }
    from
}

/// Move `id` in `order` to its adjacent enabled neighbor (`moveRight`/`moveOps`).
/// Returns `true` if order actually changed.
pub fn move_enabled(
    order: &mut Vec<String>,
    id: &str,
    delta: i32,
    is_enabled: impl Fn(&str) -> bool,
) -> bool {
    let Some(from) = order.iter().position(|x| x == id) else {
        return false;
    };
    let to = adjacent_enabled_index(order, from, delta, is_enabled);
    if from == to {
        return false;
    }
    let item = order.remove(from);
    order.insert(to, item);
    true
}

/// Canonical project key for matching against `project_filter`.
pub fn repo_key(item: &RepoHealth) -> &str {
    if !item.repo_root.is_empty() {
        &item.repo_root
    } else if !item.key.is_empty() {
        &item.key
    } else if !item.cwd.is_empty() {
        &item.cwd
    } else {
        &item.project
    }
}

pub fn session_project_key(s: &AiSession) -> &str {
    if !s.repo_root.is_empty() {
        &s.repo_root
    } else if !s.cwd.is_empty() {
        &s.cwd
    } else {
        &s.project
    }
}

pub fn project_matches(key: &str, filter: Option<&str>) -> bool {
    let Some(f) = filter else {
        return true;
    };
    if f.is_empty() {
        return true;
    }
    key == f || key.starts_with(&format!("{f}/"))
}

/// Attention mute key (`InfoView.attentionKey`).
pub fn attention_key(s: &AiSession) -> String {
    format!("{}:{}:{}:{}", s.provider, s.pid, s.attention, s.attention_reason)
}

/// True if an attention item is neither snoozed nor dismissed at `now_ms`.
pub fn attention_visible(settings: &DashboardSettings, key: &str, now_ms: i64) -> bool {
    let until = settings.attention_muted.get(key).copied().unwrap_or(0);
    until == 0 || (until > 0 && until <= now_ms)
}

/// Number of currently visible (unmuted, project-filtered) attention items.
pub fn visible_attention_count(
    snapshot: &Snapshot,
    settings: &DashboardSettings,
    project_filter: Option<&str>,
    now_ms: i64,
) -> usize {
    snapshot
        .ai
        .attention
        .iter()
        .filter(|s| project_matches(session_project_key(s), project_filter))
        .filter(|s| attention_visible(settings, &attention_key(s), now_ms))
        .count()
}

/// True if any project has unseen repository changes (`WHAT CHANGED` cyan glow).
pub fn has_unseen_changes(
    snapshot: &Snapshot,
    settings: &DashboardSettings,
    project_filter: Option<&str>,
) -> bool {
    snapshot.ai.projects.iter().any(|p| {
        if !project_matches(repo_key(p), project_filter) {
            return false;
        }
        let Some(c) = &p.changes else {
            return false;
        };
        !c.fingerprint.is_empty() && settings.seen_changes.get(repo_key(p)).map(String::as_str) != Some(c.fingerprint.as_str())
    })
}

/// True if any project has status `"blocked"` (`PROJECT HEALTH` red glow).
pub fn has_blocked_project(snapshot: &Snapshot) -> bool {
    snapshot.ai.projects.iter().any(|p| p.status == "blocked")
}

/// Compute layout geometry for a viewport of `(width, height)` with optional
/// hymission left reservation.
pub fn compute_geometry(
    width: f32,
    height: f32,
    gap: f32,
    fs: f32,
    stage_reservation: f32,
    settings: &DashboardSettings,
) -> LayoutGeometry {
    let narrow = width < 900.0;
    let right_any = settings.right_order.iter().any(|id| settings.section_enabled(id))
        || settings.section_enabled("lanes");
    let inner_w = (width - gap * 4.0 - stage_reservation).max(200.0);
    let (lw, rw) = if narrow {
        (inner_w, inner_w)
    } else if right_any {
        let rw = right_column_width(width);
        let lw = (inner_w - rw - gap).max(200.0);
        (lw, rw)
    } else {
        (inner_w, 0.0)
    };
    let heat_enabled = ["activity", "github", "gitea"]
        .iter()
        .filter(|id| settings.section_enabled(id))
        .count();
    LayoutGeometry {
        view_width: width,
        view_height: height,
        left_width: lw,
        right_width: rw,
        heat_columns: heat_columns(lw, gap, fs, heat_enabled),
        stacked_narrow: narrow,
    }
}

/// Embedded scrollbar width + spacing reserved on the right column so the
/// scrollbar never overlaps right-aligned numbers in USAGE / MACHINE / UPSTAIRS.
pub const RIGHT_SCROLLBAR_WIDTH: f32 = 6.0;
pub const RIGHT_SCROLLBAR_SPACING: f32 = 4.0;
pub const RIGHT_SCROLLBAR_GUTTER: f32 = RIGHT_SCROLLBAR_WIDTH + RIGHT_SCROLLBAR_SPACING;

/// Effective content width handed to right-column cards and footer (`P1 #1`).
/// In 2-column mode this is `geom.right_width - RIGHT_SCROLLBAR_GUTTER` (never
/// `left_width`!). In narrow stacked mode it matches `geom.right_width`.
pub fn right_card_width(geom: LayoutGeometry) -> f32 {
    if geom.stacked_narrow {
        geom.right_width.max(200.0)
    } else {
        (geom.right_width - RIGHT_SCROLLBAR_GUTTER).max(200.0)
    }
}

/// Build the complete desk / overlay layout for a surface of `(width, height)`.
pub fn desk<'a>(
    app: &'a App,
    ctx: ViewCtx<'a>,
    height: f32,
    stage_reservation: f32,
) -> Element<'a, Message> {
    let gap = ctx.sp(spacing::LG);
    let pad = ctx.sp(spacing::XL);
    let fs = ctx.theme.font_scale;
    let geom = compute_geometry(ctx.width, height, gap, fs, stage_reservation, ctx.settings);
    let on = |id: &str| ctx.settings.section_enabled(id);

    let left_ctx = ViewCtx { width: geom.left_width, ..ctx };
    let right_inner_w = right_card_width(geom);
    let right_ctx = ViewCtx { width: right_inner_w, ..ctx };
    let right_footer_ctx = ViewCtx { width: geom.right_width.max(200.0), ..ctx };
    let header_grab_h = pad + (20.0 * fs).round();
    let right_gap = (gap * 0.75).round().max(4.0);

    let attention_count = visible_attention_count(ctx.snapshot, ctx.settings, ctx.project_filter, ctx.now_ms);

    // ---- LEFT COLUMN ----
    let mut left = column![].spacing(gap).width(Length::Fixed(geom.left_width));
    let use_full_height = !geom.stacked_narrow && height >= 720.0;
    if use_full_height {
        left = left.height(Length::Fill);
    }

    // 1. SWARM BOARD ⟂ LIVE AI SESSIONS
    if on("sessions") {
        if cards::swarm_board::is_active(&left_ctx) {
            let cap_h = (height * 0.30).min(660.0 * fs).max(160.0);
            let swarm_el = cards::view_swarm_board(&app.cards, left_ctx).map(Message::Cards);
            left = left.push(container(swarm_el).width(Length::Fill).max_height(cap_h).clip(true));
        } else {
            left = left.push(cards::view_sessions(&app.cards, left_ctx).map(Message::Cards));
        }
    }

    // 2. Ops grid (WHAT CHANGED / PROJECT HEALTH / NEXT ACTIONS in `opsOrder`)
    let enabled_ops: Vec<&String> = ctx.settings.ops_order.iter().filter(|id| on(id)).collect();
    if !enabled_ops.is_empty() {
        let n = enabled_ops.len() as f32;
        let col_w = ((geom.left_width - gap * (n - 1.0)) / n).max(120.0);
        let ops_ctx = ViewCtx { width: col_w, ..left_ctx };
        let mut ops_row = row![].spacing(gap).width(Length::Fill);
        for id in enabled_ops {
            let base_card = match id.as_str() {
                "changes" => charts::view_changes_state(&app.charts, ops_ctx).map(Message::Charts),
                "projects" => charts::view_projects(ops_ctx).map(Message::Charts),
                _ => cards::view_needs_you(ops_ctx).map(Message::Cards),
            };
            let draggable = drag_reorder(
                base_card,
                DragAxis::Horizontal,
                header_grab_h,
                fs,
                Message::ReorderOps { id: id.clone(), delta: -1 },
                Message::ReorderOps { id: id.clone(), delta: 1 },
            );
            ops_row = ops_row.push(container(draggable).width(Length::FillPortion(1)));
        }
        left = left.push(ops_row);
    }

    // 3. Heatmaps (ACTIVITY / GITHUB / GITEA) with exact 3-in-2 spanning
    let heats: Vec<Which> = [
        ("activity", Which::Activity),
        ("github", Which::Github),
        ("gitea", Which::Gitea),
    ]
    .into_iter()
    .filter(|(id, _)| on(id))
    .map(|(_, w)| w)
    .collect();
    if !heats.is_empty() {
        let rows = heatmap_rows(&heats, geom.heat_columns);
        let mut grid = column![].spacing(gap).width(Length::Fill);
        for r_items in rows {
            let n = r_items.len() as f32;
            let card_w = ((geom.left_width - gap * (n - 1.0)) / n).max(160.0);
            let h_ctx = ViewCtx { width: card_w, ..left_ctx };
            let mut r = row![].spacing(gap).width(Length::Fill);
            for w in r_items {
                let card_el = charts::view_heatmap(&app.charts, w, h_ctx).map(Message::Charts);
                r = r.push(container(card_el).width(Length::FillPortion(1)));
            }
            grid = grid.push(r);
        }
        left = left.push(grid);
    }

    // 4 & 5. Flexible bottom cards: RECENT TASKS and PROCESSES · BTOP + NVTOP
    let min_flex_h = (150.0 * fs).round();
    if on("recent") {
        let el = cards::view_recent(&app.cards, left_ctx).map(Message::Cards);
        let wrapped = if use_full_height {
            container(el).width(Length::Fill).height(Length::Fill).clip(true)
        } else {
            container(el).width(Length::Fill).height(Length::Fixed(min_flex_h * 1.8)).clip(true)
        };
        left = left.push(wrapped);
    }
    if on("procs") {
        let el = charts::view_processes(&app.charts, left_ctx).map(Message::Charts);
        let wrapped = if use_full_height {
            container(el).width(Length::Fill).height(Length::Fill).clip(true)
        } else {
            container(el).width(Length::Fill).height(Length::Fixed(min_flex_h * 2.2)).clip(true)
        };
        left = left.push(wrapped);
    }

    // ---- RIGHT COLUMN ----
    let enabled_right: Vec<&String> = ctx.settings.right_order.iter().filter(|id| on(id)).collect();
    let show_right = !enabled_right.is_empty() || on("lanes");
    let mut right_cards = column![].spacing(right_gap).width(Length::Fill);
    for id in enabled_right {
        let card_el = match id.as_str() {
            "usage" => charts::view_usage(&app.charts, right_ctx).map(Message::Charts),
            "localAi" => charts::view_local_ai(&app.charts, right_ctx).map(Message::Charts),
            "machine" => charts::view_machine(right_ctx).map(Message::Charts),
            "upstairs" => charts::view_upstairs(right_ctx).map(Message::Charts),
            _ => cards::view_media_with(&app.cards, right_ctx).map(Message::Cards),
        };
        let draggable = drag_reorder(
            card_el,
            DragAxis::Vertical,
            header_grab_h,
            fs,
            Message::ReorderRight { id: id.clone(), delta: -1 },
            Message::ReorderRight { id: id.clone(), delta: 1 },
        );
        right_cards = right_cards.push(draggable);
    }
    if on("lanes") {
        right_cards = right_cards.push(cards::view_lanes(right_ctx).map(Message::Cards));
    }

    // ---- TOP MODULE STRIP ----
    let unlock_count = app.privacy_unlock.display_count(app.anim_now);
    let top_strip = strip::view(ctx, attention_count, unlock_count);

    // ---- ASSEMBLE VIEWPORT ----
    let top_inset = if ctx.keyboard_available {
        ctx.sp(spacing::XL) // Overlay covers the bar (Overlay.qml topInset = xl)
    } else {
        ctx.sp(40.0) // Desk leaves room for the Omarchy bar (InfoView.qml topInset = 40*fs)
    };
    let padding = Padding {
        top: top_inset + gap,
        right: gap * 2.0,
        bottom: gap * 2.0,
        left: gap * 2.0 + stage_reservation,
    };

    let vbar = Scrollbar::new()
        .width(RIGHT_SCROLLBAR_WIDTH)
        .scroller_width(4.0)
        .margin(1.0)
        .spacing(RIGHT_SCROLLBAR_SPACING);

    let body: Element<'a, Message> = if geom.stacked_narrow || height < 720.0 {
        let mut stacked = column![top_strip, left].spacing(gap).width(Length::Fill);
        if show_right {
            stacked = stacked.push(right_cards);
        }
        stacked = stacked.push(strip::footer(left_ctx, strip::APP_VERSION));
        scrollable(stacked)
            .direction(Direction::Vertical(vbar))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(style::scrollable_style(ctx.theme))
            .into()
    } else if show_right {
        // Reserve room for top padding, bottom padding, strip (~28*fs), gap, and footer (~18*fs)
        // so the right-column scrollable shrinks to its cards when they fit (keeping footer right
        // underneath UPSTAIRS like the golden screenshot) and caps with an embedded non-overlapping
        // scrollbar when all providers overflow — keeping `ABOUT` always visible & clickable!
        let footer_reserve = (22.0 * fs).round();
        let strip_reserve = (32.0 * fs).round();
        let right_scroll_max = (height - padding.top - padding.bottom - strip_reserve - gap - footer_reserve - right_gap)
            .max(200.0);
        let right_scroll = scrollable(right_cards)
            .direction(Direction::Vertical(vbar))
            .width(Length::Fill)
            .height(Length::Shrink)
            .style(style::scrollable_style(ctx.theme));
        let right_pane = column![
            container(right_scroll).width(Length::Fill).max_height(right_scroll_max),
            strip::footer(right_footer_ctx, strip::APP_VERSION),
            space().height(Length::Fill),
        ]
        .spacing(right_gap)
        .width(Length::Fixed(geom.right_width))
        .height(Length::Fill);
        column![
            top_strip,
            row![left, right_pane].spacing(gap).width(Length::Fill).height(Length::Fill),
        ]
        .spacing(gap)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    } else {
        column![
            top_strip,
            left,
            strip::footer(left_ctx, strip::APP_VERSION),
        ]
        .spacing(gap)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    };

    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(padding)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responsive_rules_match_qml_tests() {
        assert_eq!(heat_columns(2800.0, 8.0, 1.0, 3), 3);
        assert_eq!(heat_columns(1300.0, 8.0, 1.0, 3), 2);
        assert_eq!(heat_columns(900.0, 8.0, 1.0, 3), 1);
        assert_eq!(heat_columns(1300.0, 8.0, 1.5, 3), 1);
        assert_eq!(right_column_width(2560.0), 560.0);
        assert_eq!(right_column_width(1920.0), 538.0);
        assert_eq!(right_column_width(1440.0), 403.0);
        assert_eq!(right_column_width(640.0), 300.0);
    }

    #[test]
    fn heatmap_3_in_2_columns_spans_activity_first() {
        let all = [Which::Activity, Which::Github, Which::Gitea];
        let rows2 = heatmap_rows(&all, 2);
        assert_eq!(rows2, vec![vec![Which::Activity], vec![Which::Github, Which::Gitea]]);
        let rows3 = heatmap_rows(&all, 3);
        assert_eq!(rows3, vec![vec![Which::Activity, Which::Github, Which::Gitea]]);
        let rows1 = heatmap_rows(&all, 1);
        assert_eq!(rows1, vec![vec![Which::Activity], vec![Which::Github], vec![Which::Gitea]]);
    }

    #[test]
    fn reorder_skips_hidden_cards_like_info_settings() {
        // Nathan's dashboard.json: localAi=false, media=false; visible right order = usage, machine, upstairs
        let mut s = DashboardSettings::default();
        s.sections.insert("localAi".into(), false);
        s.sections.insert("media".into(), false);
        assert_eq!(s.right_order, ["usage", "localAi", "machine", "upstairs", "media"]);

        // Moving `usage` down (+1) skips hidden `localAi` and swaps past `machine`!
        let sections = &s.sections;
        assert!(move_enabled(&mut s.right_order, "usage", 1, |k| sections.get(k).copied().unwrap_or(true)));
        assert_eq!(s.right_order, ["localAi", "machine", "usage", "upstairs", "media"]);

        // Moving `upstairs` down (+1) has no enabled neighbor after it (media is hidden) → no-op!
        assert!(!move_enabled(&mut s.right_order, "upstairs", 1, |k| sections.get(k).copied().unwrap_or(true)));

        // Moving `upstairs` up (-1) moves above `usage`
        assert!(move_enabled(&mut s.right_order, "upstairs", -1, |k| sections.get(k).copied().unwrap_or(true)));
        assert_eq!(s.right_order, ["localAi", "machine", "upstairs", "usage", "media"]);
    }

    #[test]
    fn narrow_display_stacks_right_below_left() {
        let s = DashboardSettings::default();
        let g = compute_geometry(640.0, 480.0, 8.0, 1.0, 0.0, &s);
        assert!(g.stacked_narrow);
        assert_eq!(g.left_width, g.right_width);
        assert_eq!(g.heat_columns, 1);

        // Nathan's 2560x1440 DP-3
        let g3 = compute_geometry(2560.0, 1440.0, 8.0, 1.0, 0.0, &s);
        assert!(!g3.stacked_narrow);
        assert_eq!(g3.right_width, 560.0);
        assert_eq!(g3.left_width, 2560.0 - 560.0 - 40.0);
        assert_eq!(g3.heat_columns, 3);
        // P1 #1 regression check: right cards must receive right_width minus gutter, NEVER left_width
        assert_eq!(right_card_width(g3), 560.0 - RIGHT_SCROLLBAR_GUTTER);
        assert!(right_card_width(g3) < g3.left_width);
    }

    #[test]
    fn nathan_dashboard_json_layout_compatibility() {
        let raw = r#"{
            "version": 4,
            "sections": {
                "usage": true, "needs": true, "activity": true, "upstairs": true,
                "gitea": true, "media": false, "projects": true, "changes": true,
                "machine": true, "localAi": false, "recent": false, "github": true,
                "sessions": true
            },
            "rightOrder": ["usage", "localAi", "machine", "upstairs", "media"],
            "opsOrder": ["changes", "projects", "needs"]
        }"#;
        let s = DashboardSettings::from_json_lenient(raw);
        let enabled_ops: Vec<&str> = s.ops_order.iter().filter(|id| s.section_enabled(id)).map(String::as_str).collect();
        let enabled_right: Vec<&str> = s.right_order.iter().filter(|id| s.section_enabled(id)).map(String::as_str).collect();
        assert_eq!(enabled_ops, ["changes", "projects", "needs"]);
        assert_eq!(enabled_right, ["usage", "machine", "upstairs"]);
        assert!(s.section_enabled("procs"));
        assert!(!s.section_enabled("recent"));
        assert!(!s.section_enabled("lanes"));
    }
}
