//! MEDIA CONTROLS (UI_SPEC §5.12, section off on Nathan's desk): MPRIS via
//! zbus (prefer playing player; skip playerctld when another exists).

use iced::widget::text;
use iced::Element;

use crate::common::{Effect, ViewCtx};
use crate::widgets::card;

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    PlayPause,
    Next,
    Prev,
}

pub fn update(msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let _ = (msg, ctx);
    Effect::None
}

pub fn view<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    card(ctx.theme, "MEDIA", "no player", text("").into())
}
