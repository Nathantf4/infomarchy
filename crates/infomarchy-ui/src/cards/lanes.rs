//! HEADLESS LANES (Rust extension, UI_SPEC §5.13; section `lanes`, default
//! off): provider tag · lane/cwd · cpu/rss/proc · age · busy dot.

use iced::widget::{column, text};
use iced::Element;
use infomarchy_core::theme::font;

use crate::common::{color, Effect, ViewCtx};
use crate::widgets::{card, MONO};

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Focus { pid: i32 },
}

pub fn update(msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let _ = (msg, ctx);
    Effect::None
}

pub fn view<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let lanes = ctx.snapshot.ai.headless_lanes();
    let n = lanes.len();
    let rows = lanes.into_iter().map(|l| {
        text(format!("{} · {} · {:.0}%", l.provider, l.cwd, l.cpu_pct)).font(MONO).size(ctx.px(font::BODY_SMALL))
            .color(color(ctx.theme.provider_color(&l.provider))).into()
    });
    card(ctx.theme, "HEADLESS LANES", &format!("{n} running"), column(rows).into())
}
