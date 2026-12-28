//! Session INSPECTOR modal (right-click a session): details, hosts, git,
//! resources, actions (focus / stop with confirm / end / resume / copy).

use iced::widget::text;
use iced::Element;

use crate::common::{Effect, ViewCtx};

#[derive(Debug, Default, Clone)]
pub struct InspectorUi {
    /// pid of the inspected session.
    pub open: Option<i32>,
    pub confirm_stop: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Close,
}

pub fn update(ui: &mut InspectorUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let _ = ctx;
    match msg {
        Msg::Close => { ui.open = None; Effect::None }
    }
}

pub fn view<'a>(ui: &'a InspectorUi, ctx: ViewCtx<'a>) -> Option<Element<'a, Msg>> {
    let pid = ui.open?;
    let s = ctx.snapshot.ai.sessions.iter().find(|s| s.pid == pid)?;
    Some(crate::widgets::card(ctx.theme, "SESSION", &s.provider, text(s.topic.clone()).into()))
}
