//! RECENT TASKS · WHAT GOT ASKED (UI_SPEC §5.6): search (overlay only),
//! heatmap-cell/provider filters, pins, virtualized list, prompt drawer.

use iced::widget::{column, text};
use iced::Element;
use infomarchy_core::theme::font;

use crate::common::{color, Effect, ViewCtx};
use crate::widgets::{card, MONO};

#[derive(Debug, Default, Clone)]
pub struct RecentUi {
    pub search: String,
    /// Open prompt drawer: pin key of the row.
    pub drawer: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Search(String),
    OpenDrawer(String),
    CloseDrawer,
    Pin { key: String, pinned: bool },
}

pub fn update(ui: &mut RecentUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let _ = ctx;
    match msg {
        Msg::Search(s) => { ui.search = s; Effect::None }
        Msg::OpenDrawer(k) => { ui.drawer = Some(k); Effect::None }
        Msg::CloseDrawer => { ui.drawer = None; Effect::None }
        Msg::Pin { key, pinned } => Effect::Settings(crate::common::SettingsChange::PinPrompt { key, pinned }),
    }
}

pub fn view<'a>(ui: &'a RecentUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let _ = ui;
    let rows = ctx.snapshot.ai.recent.iter().take(40).map(|r| {
        let t = if ctx.privacy { infomarchy_core::redact::privacy_prompt(&r.text) } else { r.text.clone() };
        text(format!("{} · {} · {}", r.provider, r.project, t)).font(MONO).size(ctx.px(font::BODY_SMALL))
            .color(color(ctx.theme.text_dim())).into()
    });
    card(ctx.theme, "RECENT TASKS · WHAT GOT ASKED", "", column(rows).into())
}

pub fn view_drawer<'a>(ui: &'a RecentUi, ctx: ViewCtx<'a>) -> Option<Element<'a, Msg>> {
    let key = ui.drawer.as_ref()?;
    let r = ctx.snapshot.ai.recent.iter().find(|r| &r.pin_key() == key)?;
    Some(card(ctx.theme, "PROMPT", &r.provider, text(r.text.clone()).into()))
}
