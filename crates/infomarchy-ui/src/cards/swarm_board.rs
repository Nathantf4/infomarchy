//! SWARM BOARD (UI_SPEC §5.2, Nathan's): replaces LIVE AI SESSIONS while ≥1
//! swarm is live; ≤2 panels side by side; header counts; roster rows
//! (glyph · name · task · → now · age); `retired (N)`; `#seq hh:mm agent → to
//! text` feed. Left click = focus coordinator, right = inspect.

use iced::widget::{column, row, text};
use iced::{Element, Length};
use infomarchy_core::theme::font;

use crate::common::{color, Effect, ViewCtx};
use crate::widgets::{card, MONO};

#[derive(Debug, Default, Clone)]
pub struct SwarmUi {
    pub expanded: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Focus { swarm_id: String },
    Inspect { swarm_id: String },
}

pub fn update(ui: &mut SwarmUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::Inspect { swarm_id } => { ui.expanded = Some(swarm_id); Effect::None }
        Msg::Focus { swarm_id } => {
            let pid = ctx.snapshot.ai.swarms.live.iter().find(|s| s.id == swarm_id).and_then(|s| s.session_pid);
            Effect::Action(infomarchy_core::ActionRequest::FocusSwarm { swarm_id, pid })
        }
    }
}

/// True when the swarm board should replace the sessions card.
pub fn is_active(ctx: &ViewCtx<'_>) -> bool {
    !ctx.snapshot.ai.swarms.live.is_empty()
}

pub fn view<'a>(ui: &'a SwarmUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let _ = ui;
    let b = &ctx.snapshot.ai.swarms;
    let (n, working, review) = b.header_counts();
    let panels = b.live.iter().map(|s| {
        let members = s.members.iter().map(|m| {
            text(format!("{:<14} {:<24} {}", m.name, m.task, m.now)).font(MONO).size(ctx.px(font::BODY_SMALL))
                .color(color(ctx.theme.foreground)).into()
        });
        column![
            text(s.title.clone()).font(MONO).size(22.0 * ctx.theme.font_scale).color(color(ctx.theme.foreground)),
            column(members),
        ]
        .width(Length::Fill)
        .into()
    });
    let hint = format!("{n} swarms · {working} working · {review} in review · left focus · right inspect");
    card(ctx.theme, "SWARM BOARD", &hint, row(panels).spacing(ctx.sp(10.0)).into())
}
