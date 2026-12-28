//! WHAT CHANGED + PROJECT HEALTH (UI_SPEC §5.4): unseen change fingerprints
//! (`seenChanges`), status tags (CHANGED / NO REPO / CI …), agent counts,
//! OPEN tag, click = project filter.

use iced::widget::{column, text};
use iced::Element;
use infomarchy_core::theme::font;

use crate::common::{color, Effect, SettingsChange, ViewCtx};
use crate::widgets::{card, MONO};

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Filter(String),
    MarkSeen { repo: String, fingerprint: String },
}

pub fn update(msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let _ = ctx;
    match msg {
        Msg::Filter(repo) => Effect::ProjectFilter(Some(repo)),
        Msg::MarkSeen { repo, fingerprint } => Effect::Settings(SettingsChange::MarkChangesSeen { repo, fingerprint }),
    }
}

pub fn view_changes<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let rows = ctx.snapshot.ai.projects.iter().filter_map(|p| p.changes.as_ref().map(|c| (p, c))).map(|(p, c)| {
        text(format!("{} · {} files", p.project, c.count)).font(MONO).size(ctx.px(font::CAPTION))
            .color(color(ctx.theme.foreground)).into()
    });
    card(ctx.theme, "WHAT CHANGED", "click to inspect", column(rows).into())
}

pub fn view_projects<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let rows = ctx.snapshot.ai.projects.iter().map(|p| {
        text(format!("{} · {} · {} AI", p.status.to_uppercase(), p.project, p.agents.len())).font(MONO)
            .size(ctx.px(font::CAPTION)).color(color(ctx.theme.foreground)).into()
    });
    let hint = format!("{} repos · click to filter", ctx.snapshot.ai.projects.len());
    card(ctx.theme, "PROJECT HEALTH", &hint, column(rows).into())
}
