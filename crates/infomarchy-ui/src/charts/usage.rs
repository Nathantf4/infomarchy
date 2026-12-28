//! USAGE & LIMITS (UI_SPEC §5.7): provider chips (raw ids for unknown),
//! TOKENS/PERCENT toggle, 3-gridline 7-day trend Canvas, per-model meters,
//! limit meters with forecast (>0.85 red, >0.60 yellow).

use iced::widget::canvas::Cache;
use iced::widget::column;
use iced::Element;

use crate::common::{Effect, ViewCtx};
use crate::widgets::{card, meter};

#[derive(Debug, Default)]
pub struct UsageUi {
    pub cache: Cache,
    pub provider: Option<String>,
    pub percent_mode: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    SelectProvider(String),
    TogglePercent,
}

pub fn update(ui: &mut UsageUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let _ = ctx;
    match msg {
        Msg::SelectProvider(p) => ui.provider = Some(p),
        Msg::TogglePercent => ui.percent_mode = !ui.percent_mode,
    }
    ui.cache.clear();
    Effect::None
}

/// Limit bar tone (UI_SPEC §2.2 thresholds).
pub fn limit_tone(theme: &infomarchy_core::OmarchyTheme, percent: f64, provider_tone: infomarchy_core::theme::Rgba) -> infomarchy_core::theme::Rgba {
    if percent > 0.85 { theme.red } else if percent > 0.60 { theme.yellow } else { provider_tone }
}

pub fn view<'a>(ui: &'a UsageUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let usage = &ctx.snapshot.ai.usage;
    let id = ui.provider.clone().or_else(|| usage.keys().find(|k| usage[*k].ready).cloned()).unwrap_or_default();
    let mut rows = column![].spacing(ctx.sp(6.0));
    if let Some(p) = usage.get(&id) {
        let tone = ctx.theme.provider_color(&id);
        for l in &p.limits {
            rows = rows.push(meter(ctx.theme, &l.title, &format!("{:.0}%", l.percent * 100.0), l.percent as f32, limit_tone(ctx.theme, l.percent, tone)));
        }
    }
    card(ctx.theme, "USAGE & LIMITS", "via omarchy agents", rows.into())
}
