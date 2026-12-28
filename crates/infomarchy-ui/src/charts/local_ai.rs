//! LOCAL AI (UI_SPEC §5.8): Ollama up/down, loaded models + VRAM, model
//! picker (`selectedOllamaModel`), LOAD / UNLOAD / CLOSE tags.

use iced::widget::text;
use iced::Element;

use crate::common::{Effect, ViewCtx};
use crate::widgets::card;

#[derive(Debug, Default)]
pub struct LocalAiUi {
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Select(String),
    Load(String),
    Unload(String),
}

pub fn update(ui: &mut LocalAiUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let host = (!ctx.settings.ollama_host.is_empty()).then(|| ctx.settings.ollama_host.clone());
    match msg {
        Msg::Select(m) => Effect::Settings(crate::common::SettingsChange::SelectOllamaModel(m)),
        Msg::Load(model) => { ui.busy = true; Effect::Action(infomarchy_core::ActionRequest::OllamaLoad { model, host }) }
        Msg::Unload(model) => { ui.busy = true; Effect::Action(infomarchy_core::ActionRequest::OllamaUnload { model, host }) }
    }
}

pub fn view<'a>(ui: &'a LocalAiUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let _ = ui;
    let o = &ctx.snapshot.ai.providers.ollama;
    let hint = if o.up { format!("{} models", o.model_count) } else { "ollama down".into() };
    card(ctx.theme, "LOCAL AI", &hint, text("").into())
}
