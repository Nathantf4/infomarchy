//! NEXT ACTIONS (UI_SPEC §5.3): status chips (ALERTS, QUIET 22–08, provider
//! toggles), signals list, `⚠ SHARED · repo · N agents` tags, snooze/dismiss.

use iced::widget::{column, text};
use iced::Element;
use infomarchy_core::theme::font;

use crate::common::{color, Effect, SettingsChange, ViewCtx};
use crate::widgets::{card, MONO};

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    ToggleAlerts,
    ToggleQuietHours,
    Focus { pid: i32 },
    Snooze { key: String, minutes: u32 },
    Dismiss { key: String },
}

pub fn update(msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::ToggleAlerts => Effect::Settings(SettingsChange::NotificationsEnabled(!ctx.settings.notifications_enabled)),
        Msg::ToggleQuietHours => Effect::Settings(SettingsChange::QuietHoursEnabled(!ctx.settings.quiet_hours_enabled)),
        Msg::Snooze { key, minutes } => Effect::Settings(SettingsChange::MuteAttention {
            key, until: Some(ctx.now_ms + i64::from(minutes) * 60_000),
        }),
        Msg::Dismiss { key } => Effect::Settings(SettingsChange::MuteAttention { key, until: Some(-1) }),
        Msg::Focus { pid } => ctx.snapshot.ai.sessions.iter().find(|s| s.pid == pid).map_or(Effect::None, |s| {
            Effect::Action(infomarchy_core::ActionRequest::FocusSession {
                provider: s.provider.clone(), pid, started_at: s.started_at,
            })
        }),
    }
}

pub fn view<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let att = &ctx.snapshot.ai.attention;
    let rows = att.iter().take(6).map(|s| {
        text(format!("{} · {}", s.project, s.attention_reason)).font(MONO).size(ctx.px(font::BODY_SMALL))
            .color(color(ctx.theme.yellow)).into()
    });
    let hint = format!("{} signals · {} shared repos", att.len(), ctx.snapshot.ai.collisions.len());
    card(ctx.theme, "NEXT ACTIONS", &hint, column(rows).into())
}
