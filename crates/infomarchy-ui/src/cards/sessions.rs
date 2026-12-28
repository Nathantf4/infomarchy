//! LIVE AI SESSIONS (UI_SPEC §5.1): provider-tinted session cards in a
//! computed wrap grid, busy pulse, attention glow, keyboard ring (J/K/Enter),
//! left = focus, right = inspect, quiet sessions grouped via `quiet`.

use iced::widget::{column, text};
use iced::Element;
use infomarchy_core::theme::font;

use crate::common::{color, Effect, ViewCtx};
use crate::widgets::{card, MONO};

#[derive(Debug, Default, Clone)]
pub struct SessionsUi {
    pub hovered: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Focus { pid: i32 },
    Inspect { pid: i32 },
    Hover(Option<i32>),
}

pub fn update(ui: &mut SessionsUi, inspector: &mut super::inspector::InspectorUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::Hover(p) => { ui.hovered = p; Effect::None }
        Msg::Inspect { pid } => { inspector.open = Some(pid); Effect::None }
        Msg::Focus { pid } => ctx.snapshot.ai.sessions.iter().find(|s| s.pid == pid).map_or(Effect::None, |s| {
            Effect::Action(infomarchy_core::ActionRequest::FocusSession {
                provider: s.provider.clone(), pid: s.pid, started_at: s.started_at,
            })
        }),
    }
}

pub fn view<'a>(ui: &'a SessionsUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let _ = ui;
    let sessions = &ctx.snapshot.ai.sessions;
    let rows = sessions.iter().take(12).map(|s| {
        text(format!("{} · {} · {}", s.provider, s.project, s.topic))
            .font(MONO).size(ctx.px(font::BODY_SMALL)).color(color(ctx.theme.provider_color(&s.provider))).into()
    });
    card(ctx.theme, "LIVE AI SESSIONS", &format!("{} live", sessions.len()), column(rows).into())
}
