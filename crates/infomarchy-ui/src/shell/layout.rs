//! Frame layout (UI_SPEC §4): strip, LEFT column (swarm ⟂ sessions, ops row
//! in `opsOrder`, heatmap grid, recent, processes), RIGHT column (fixed
//! `clamp(0.28·W, 300, 560)`, `rightOrder`, legend). Owned by **ui-shell**.

use iced::widget::{column, container, row, scrollable};
use iced::{Element, Length};

use super::{App, Message};
use crate::charts::heatmap::Which;
use crate::common::ViewCtx;
use crate::{cards, charts};

/// Right column width for a surface of width `w`.
pub fn right_column_width(w: f32) -> f32 {
    (0.28 * w).clamp(300.0, 560.0).round()
}

/// Heatmap grid columns (heatmap-layout.test.ts: 2800→3, 1300→2, 900→1, 1300@1.5→1).
pub fn heat_columns(w: f32, gap: f32, fs: f32, enabled: usize) -> usize {
    let per = 540.0 * fs + gap;
    (((w + gap) / per).floor() as usize).min(enabled).max(1)
}

pub fn desk<'a>(app: &'a App, ctx: ViewCtx<'a>) -> Element<'a, Message> {
    let gap = ctx.sp(8.0);
    let rw = right_column_width(ctx.width);
    let lw = (ctx.width - rw - 5.0 * gap).max(200.0);
    let left_ctx = ViewCtx { width: lw, ..ctx };
    let right_ctx = ViewCtx { width: rw, ..ctx };
    let on = |id: &str| ctx.settings.section_enabled(id);

    let mut left = column![].spacing(gap).width(Length::Fixed(lw));
    if cards::swarm_board::is_active(&left_ctx) {
        left = left.push(cards::view_swarm_board(&app.cards, left_ctx).map(Message::Cards));
    } else if on("sessions") {
        left = left.push(cards::view_sessions(&app.cards, left_ctx).map(Message::Cards));
    }
    let mut ops = row![].spacing(gap);
    for id in &ctx.settings.ops_order {
        if !on(id) { continue; }
        ops = ops.push(match id.as_str() {
            "changes" => charts::view_changes(left_ctx).map(Message::Charts),
            "projects" => charts::view_projects(left_ctx).map(Message::Charts),
            _ => cards::view_needs_you(left_ctx).map(Message::Cards),
        });
    }
    left = left.push(ops);
    let heats: Vec<Which> = [("activity", Which::Activity), ("github", Which::Github), ("gitea", Which::Gitea)]
        .into_iter().filter(|(id, _)| on(id)).map(|(_, w)| w).collect();
    if !heats.is_empty() {
        let cols = heat_columns(lw, gap, ctx.theme.font_scale, heats.len());
        let mut grid = column![].spacing(gap);
        for chunk in heats.chunks(cols) {
            let mut r = row![].spacing(gap);
            for w in chunk {
                r = r.push(charts::view_heatmap(&app.charts, *w, left_ctx).map(Message::Charts));
            }
            grid = grid.push(r);
        }
        left = left.push(grid);
    }
    if on("recent") {
        left = left.push(cards::view_recent(&app.cards, left_ctx).map(Message::Cards));
    }
    if on("procs") {
        left = left.push(charts::view_processes(&app.charts, left_ctx).map(Message::Charts));
    }

    let mut right = column![].spacing(gap).width(Length::Fixed(rw));
    for id in &ctx.settings.right_order {
        if !on(id) { continue; }
        right = right.push(match id.as_str() {
            "usage" => charts::view_usage(&app.charts, right_ctx).map(Message::Charts),
            "localAi" => charts::view_local_ai(&app.charts, right_ctx).map(Message::Charts),
            "machine" => charts::view_machine(right_ctx).map(Message::Charts),
            "upstairs" => charts::view_upstairs(right_ctx).map(Message::Charts),
            _ => cards::view_media(right_ctx).map(Message::Cards),
        });
    }
    if on("lanes") {
        right = right.push(cards::view_lanes(right_ctx).map(Message::Cards));
    }

    container(scrollable(
        column![super::strip::view(ctx), row![left, right].spacing(gap)].spacing(gap),
    ))
    .padding(iced::Padding { top: ctx.sp(40.0) + gap, right: gap * 2.0, bottom: gap * 2.0, left: gap * 2.0 })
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
        assert_eq!(right_column_width(640.0), 300.0);
    }
}
