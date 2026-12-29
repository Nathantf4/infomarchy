//! NEXT ACTIONS (UI_SPEC §5.3, `InfoView.qml:2065-2146`):
//! Matches Nathan's screenshot:
//! - Header `NEXT ACTIONS`, right hint `N signals · M shared repos`, breathing
//!   yellow glow outline while any attention item is visible.
//! - Control chips (wrapped Flow): `ALERTS ON/OFF`, `QUIET HH–HH ON/OFF`
//!   (from `quietStartHour`/`quietEndHour`), per-provider mute chips
//!   (`Antigravity ●`, `Claude ●`).
//! - Up to 3 active signal rows (click primary action / `COPY DETAIL` / `10M`
//!   snooze / `×` permanent dismiss).
//! - Shared repo chips (`⚠ SHARED · repo · N agents`).
//! - Empty state: `"nothing waiting — all sessions can continue"`.

use iced::widget::{column, container, row, text};
use iced::{Alignment, Border, Element, Length};
use infomarchy_core::repo::RepoCollision;
use infomarchy_core::session::AiSession;
use infomarchy_core::theme::{font, spacing};
use infomarchy_core::{ActionRequest, DashboardSettings};

use super::{
    action_tag, can_open_project, can_resume, estimate_tag_width, focus_session_effect, format_ago,
    glow_card, project_key_collision, project_key_session, project_matches_key, provider_label,
    wrap_flow,
};
use crate::common::{color, Effect, SettingsChange, ViewCtx};
use crate::widgets::elide::{elide_middle, elide_right};
use crate::widgets::{MONO, MONO_BOLD};

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    ToggleAlerts,
    ToggleQuietHours,
    ToggleProvider(String),
    Focus { pid: i32 },
    Activate { pid: i32, provider: String, session: String },
    CopyDetail(String),
    Snooze { key: String, minutes: u32 },
    Dismiss { key: String },
}

pub fn update(msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::ToggleAlerts => {
            Effect::Settings(SettingsChange::NotificationsEnabled(!ctx.settings.notifications_enabled))
        }
        Msg::ToggleQuietHours => {
            Effect::Settings(SettingsChange::QuietHoursEnabled(!ctx.settings.quiet_hours_enabled))
        }
        Msg::ToggleProvider(provider) => {
            let key = provider.to_ascii_lowercase();
            let currently_on = notification_provider_enabled(ctx.settings, &key);
            Effect::Settings(SettingsChange::NotificationProvider {
                provider: key,
                enabled: !currently_on,
            })
        }
        Msg::Snooze { key, minutes } => Effect::Settings(SettingsChange::MuteAttention {
            key,
            until: Some(ctx.now_ms + i64::from(minutes) * 60_000),
        }),
        Msg::Dismiss { key } => {
            Effect::Settings(SettingsChange::MuteAttention { key, until: Some(-1) })
        }
        Msg::CopyDetail(text) => {
            if text.is_empty() {
                Effect::None
            } else {
                Effect::Action(ActionRequest::CopyText { text })
            }
        }
        Msg::Focus { pid } => ctx
            .snapshot
            .ai
            .sessions
            .iter()
            .find(|s| s.pid == pid)
            .map_or(Effect::None, |s| {
                Effect::batch([focus_session_effect(s), Effect::CloseOverlay])
            }),
        Msg::Activate { pid, provider, session } => {
            let found = ctx
                .snapshot
                .ai
                .attention
                .iter()
                .chain(ctx.snapshot.ai.sessions.iter())
                .find(|s| s.pid == pid && s.provider == provider && s.session == session)
                .or_else(|| ctx.snapshot.ai.sessions.iter().find(|s| s.pid == pid));
            found.map_or(Effect::None, activate_attention_effect)
        }
    }
}

// ---------------------------------------------------------------------------
// Pure helpers (exact InfoView.qml / InfoSettings.qml parity)
// ---------------------------------------------------------------------------

/// `InfoView.attentionKey`: `provider:pid:attention:attentionReason`.
pub fn attention_key(s: &AiSession) -> String {
    format!("{}:{}:{}:{}", s.provider, s.pid, s.attention, s.attention_reason)
}

/// `InfoSettings.attentionVisible(key, now)`:
/// visible if absent/0, or positive snooze has expired (`until <= now`). `-1` = dismissed forever.
pub fn attention_visible(settings: &DashboardSettings, key: &str, now_ms: i64) -> bool {
    match settings.attention_muted.get(key).copied() {
        None | Some(0) => true,
        Some(until) if until > 0 => until <= now_ms,
        Some(_) => false,
    }
}

/// `InfoSettings.notificationProviderEnabled`: missing defaults to `true`.
pub fn notification_provider_enabled(settings: &DashboardSettings, provider: &str) -> bool {
    let key = provider.to_ascii_lowercase();
    settings.notification_providers.get(&key).copied().unwrap_or(true)
}

/// Unique lowercased active providers across `allSessions` in first-appearance order.
pub fn active_notification_providers(sessions: &[AiSession]) -> Vec<String> {
    let mut out = Vec::new();
    for s in sessions {
        let key = s.provider.to_ascii_lowercase();
        if !key.is_empty() && !out.iter().any(|p| p == &key) {
            out.push(key);
        }
    }
    out
}

/// Configured quiet-hours chip label (`QUIET 22–08 OFF`, never hardcoded).
pub fn quiet_chip_label(settings: &DashboardSettings) -> String {
    format!(
        "QUIET {:02}–{:02} {}",
        settings.quiet_start_hour,
        settings.quiet_end_hour,
        if settings.quiet_hours_enabled { "ON" } else { "OFF" }
    )
}

/// `InfoView.attentionPrimaryLabel`.
pub fn attention_primary_label(s: &AiSession) -> &'static str {
    let has_window = s.window.as_ref().is_some_and(|w| !w.address.is_empty());
    if !has_window && can_resume(&s.provider, &s.session) {
        return "RESUME";
    }
    if !has_window && can_open_project(&s.cwd) {
        return "OPEN PROJECT";
    }
    match s.attention_action.as_str() {
        "answer" => "ANSWER",
        "review" => "REVIEW",
        "resolve" => "RESOLVE",
        _ => "FOCUS",
    }
}

/// `InfoView.activateAttention`.
pub fn activate_attention_effect(s: &AiSession) -> Effect {
    if s.window.as_ref().is_some_and(|w| !w.address.is_empty()) {
        return Effect::batch([focus_session_effect(s), Effect::CloseOverlay]);
    }
    if can_resume(&s.provider, &s.session) {
        return Effect::batch([
            Effect::Action(ActionRequest::ResumeSession {
                provider: s.provider.clone(),
                session: s.session.clone(),
                cwd: s.cwd.clone(),
            }),
            Effect::CloseOverlay,
        ]);
    }
    if can_open_project(&s.cwd) {
        return Effect::batch([
            Effect::Action(ActionRequest::OpenPath { path: s.cwd.clone() }),
            Effect::CloseOverlay,
        ]);
    }
    Effect::None
}

pub fn visible_attention<'a>(ctx: &ViewCtx<'a>) -> Vec<&'a AiSession> {
    ctx.snapshot
        .ai
        .attention
        .iter()
        .filter(|s| {
            project_matches_key(project_key_session(s), ctx.project_filter)
                && attention_visible(ctx.settings, &attention_key(s), ctx.now_ms)
        })
        .collect()
}

pub fn visible_collisions<'a>(ctx: &ViewCtx<'a>) -> Vec<&'a RepoCollision> {
    ctx.snapshot
        .ai
        .collisions
        .iter()
        .filter(|c| project_matches_key(project_key_collision(c), ctx.project_filter))
        .collect()
}

/// True when NEXT ACTIONS should show the breathing yellow glow outline.
pub fn has_glow(ctx: &ViewCtx<'_>) -> bool {
    !visible_attention(ctx).is_empty()
}

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

pub fn view<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let att = visible_attention(&ctx);
    let cols = visible_collisions(&ctx);

    let pad = ctx.sp(spacing::XL);
    let sm = ctx.sp(spacing::SM);
    let xs = ctx.sp(spacing::XS);
    // `shell/layout.rs` already passes this card's own column width in `ctx.width`.
    let inner_w = (ctx.width - 2.0 * pad - 2.0).max(160.0);

    let caption_px = ctx.px(font::CAPTION);
    let body_small_px = ctx.px(font::BODY_SMALL);

    // ---- Header control chips (Flow) ----
    let mut chips: Vec<(f32, Element<'a, Msg>)> = Vec::new();
    let alerts_lbl = if ctx.settings.notifications_enabled { "ALERTS ON" } else { "ALERTS OFF" };
    let alerts_tone = if ctx.settings.notifications_enabled {
        ctx.theme.green
    } else {
        ctx.theme.text_faint()
    };
    chips.push((
        estimate_tag_width(ctx.theme, alerts_lbl),
        action_tag(ctx.theme, alerts_lbl, alerts_tone, 1.0, None, false, Some(Msg::ToggleAlerts)),
    ));

    let quiet_lbl = quiet_chip_label(ctx.settings);
    let quiet_tone = if ctx.settings.quiet_hours_enabled {
        ctx.theme.yellow
    } else {
        ctx.theme.text_faint()
    };
    chips.push((
        estimate_tag_width(ctx.theme, &quiet_lbl),
        action_tag(ctx.theme, &quiet_lbl, quiet_tone, 1.0, None, false, Some(Msg::ToggleQuietHours)),
    ));

    for prov in active_notification_providers(&ctx.snapshot.ai.sessions) {
        let enabled = notification_provider_enabled(ctx.settings, &prov);
        let lbl = format!("{} {}", provider_label(&prov), if enabled { "●" } else { "○" });
        let tone = if enabled { ctx.theme.provider_color(&prov) } else { ctx.theme.text_faint() };
        chips.push((
            estimate_tag_width(ctx.theme, &lbl),
            action_tag(ctx.theme, &lbl, tone, 1.0, None, false, Some(Msg::ToggleProvider(prov))),
        ));
    }

    let mut body = column![wrap_flow(chips, inner_w, xs, xs)]
        .spacing(sm)
        .width(Length::Fill);

    // ---- Up to 3 active attention rows ----
    let radius = ctx.theme.radius;
    for s in att.iter().take(3) {
        let tone = match s.attention.as_str() {
            "blocked" => ctx.theme.red,
            "waiting" => ctx.theme.yellow,
            _ => ctx.theme.green,
        };
        let badge = match s.attention.as_str() {
            "blocked" => "⚠ BLOCKED",
            "waiting" => "? WAITING",
            _ => "✓ REVIEW",
        };
        let row_inner_w = (inner_w - 2.0 * sm - 2.0).max(120.0);
        let ago = format_ago(s.started_at, ctx.now_ms);
        let proj_w = (row_inner_w - estimate_tag_width(ctx.theme, badge) - 44.0).max(40.0);
        let proj = elide_middle(&s.project, proj_w, body_small_px);

        let top_row = row![
            action_tag(ctx.theme, badge, tone, 1.0, None, false, None),
            text(proj)
                .font(MONO_BOLD)
                .size(body_small_px)
                .color(color(ctx.theme.foreground))
                .width(Length::Fill),
            text(ago).font(MONO).size(caption_px).color(color(ctx.theme.text_faint())),
        ]
        .spacing(xs)
        .align_y(Alignment::Center);

        let reason_raw = if s.attention_reason.is_empty() {
            "session needs attention"
        } else {
            s.attention_reason.as_str()
        };
        let reason = text(elide_right(reason_raw, row_inner_w, body_small_px))
            .font(MONO)
            .size(body_small_px)
            .color(color(tone));

        let mut act_chips: Vec<(f32, Element<'a, Msg>)> = Vec::new();
        let primary_lbl = attention_primary_label(s);
        act_chips.push((
            estimate_tag_width(ctx.theme, primary_lbl),
            action_tag(
                ctx.theme,
                primary_lbl,
                tone,
                1.0,
                None,
                false,
                Some(Msg::Activate {
                    pid: s.pid,
                    provider: s.provider.clone(),
                    session: s.session.clone(),
                }),
            ),
        ));
        if !s.attention_detail.is_empty() {
            let lbl = "COPY DETAIL";
            act_chips.push((
                estimate_tag_width(ctx.theme, lbl),
                action_tag(
                    ctx.theme,
                    lbl,
                    ctx.theme.cyan,
                    1.0,
                    None,
                    false,
                    Some(Msg::CopyDetail(s.attention_detail.clone())),
                ),
            ));
        }
        let key = attention_key(s);
        act_chips.push((
            estimate_tag_width(ctx.theme, "10M"),
            action_tag(
                ctx.theme,
                "10M",
                ctx.theme.text_dim(),
                1.0,
                None,
                false,
                Some(Msg::Snooze { key: key.clone(), minutes: 10 }),
            ),
        ));
        act_chips.push((
            estimate_tag_width(ctx.theme, "×"),
            action_tag(
                ctx.theme,
                "×",
                ctx.theme.text_faint(),
                1.0,
                None,
                false,
                Some(Msg::Dismiss { key }),
            ),
        ));

        let bg = color(tone.alpha(0.07));
        let border = color(tone.alpha(0.35));
        let card_row = container(
            column![top_row, reason, wrap_flow(act_chips, row_inner_w, xs, xs)].spacing(xs),
        )
        .padding(sm)
        .width(Length::Fill)
        .style(move |_t| container::Style {
            background: Some(bg.into()),
            border: Border { color: border, width: 1.0, radius: radius.into() },
            ..Default::default()
        });
        body = body.push(card_row);
    }

    // ---- Shared repo collision chips ----
    if !cols.is_empty() {
        let mut shared_chips: Vec<(f32, Element<'a, Msg>)> = Vec::with_capacity(cols.len());
        for c in &cols {
            let lbl = format!("⚠ SHARED · {} · {} agents", c.project, c.agents.len());
            shared_chips.push((
                estimate_tag_width(ctx.theme, &lbl),
                action_tag(ctx.theme, &lbl, ctx.theme.yellow, 1.0, Some(inner_w), false, None),
            ));
        }
        body = body.push(wrap_flow(shared_chips, inner_w, xs, xs));
    }

    // ---- Empty state ----
    if att.is_empty() && cols.is_empty() {
        body = body.push(
            text("nothing waiting — all sessions can continue")
                .font(MONO)
                .size(body_small_px)
                .color(color(ctx.theme.green)),
        );
    }

    let hint = format!("{} signals · {} shared repos", att.len(), cols.len());
    let glow = (!att.is_empty()).then_some(ctx.theme.yellow);
    glow_card(ctx, "NEXT ACTIONS", &hint, glow, body.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use infomarchy_core::session::WindowRef;
    use infomarchy_core::{OmarchyTheme, Snapshot};

    #[test]
    fn quiet_chip_reflects_configured_hours_not_hardcoded() {
        let mut s = DashboardSettings::default();
        assert_eq!(quiet_chip_label(&s), "QUIET 22–08 OFF");
        s.quiet_start_hour = 1;
        s.quiet_end_hour = 6;
        s.quiet_hours_enabled = true;
        assert_eq!(quiet_chip_label(&s), "QUIET 01–06 ON");
    }

    #[test]
    fn attention_snooze_and_dismiss_visibility_rules() {
        let mut s = DashboardSettings::default();
        let key = "claude:42:waiting:needs answer";
        assert!(attention_visible(&s, key, 1000));
        // Snoozed until 2000
        s.attention_muted.insert(key.into(), 2000);
        assert!(!attention_visible(&s, key, 1500));
        assert!(attention_visible(&s, key, 2000));
        // Dismissed forever (-1)
        s.attention_muted.insert(key.into(), -1);
        assert!(!attention_visible(&s, key, i64::MAX));
    }

    #[test]
    fn primary_label_and_activate_fallbacks() {
        let with_win = AiSession {
            provider: "claude".into(),
            pid: 10,
            attention_action: "answer".into(),
            window: Some(WindowRef { address: "0x1".into(), ..Default::default() }),
            ..Default::default()
        };
        assert_eq!(attention_primary_label(&with_win), "ANSWER");

        let resumable = AiSession {
            provider: "claude".into(),
            pid: 10,
            session: "sess_12345678".into(),
            cwd: "~/Code/x".into(),
            ..Default::default()
        };
        assert_eq!(attention_primary_label(&resumable), "RESUME");
        assert!(matches!(
            activate_attention_effect(&resumable),
            Effect::Batch(_)
        ));

        let openable = AiSession {
            provider: "unknown".into(),
            pid: 10,
            cwd: "~/Code/x".into(),
            ..Default::default()
        };
        assert_eq!(attention_primary_label(&openable), "OPEN PROJECT");
    }

    #[test]
    fn provider_toggles_preserve_order_and_default_enabled() {
        let sessions = vec![
            AiSession { provider: "Antigravity".into(), ..Default::default() },
            AiSession { provider: "claude".into(), ..Default::default() },
            AiSession { provider: "antigravity".into(), ..Default::default() },
        ];
        assert_eq!(active_notification_providers(&sessions), ["antigravity", "claude"]);

        let settings = DashboardSettings::default();
        assert!(notification_provider_enabled(&settings, "claude"));
        let snap = Snapshot::default();
        let theme = OmarchyTheme::default();
        let ctx = ViewCtx {
            snapshot: &snap,
            settings: &settings,
            theme: &theme,
            privacy: false,
            keyboard_available: true,
            now_ms: 1000,
            anim: Instant::now(),
            width: 900.0,
            project_filter: None,
            selected_pid: None,
        };
        assert_eq!(
            update(Msg::ToggleProvider("claude".into()), &ctx),
            Effect::Settings(SettingsChange::NotificationProvider {
                provider: "claude".into(),
                enabled: false,
            })
        );
    }

    #[test]
    fn header_chips_fit_on_single_row_at_2560_ops_column_width() {
        // At 2560×1440 with 3 ops cards, layout.rs passes ~647px as ctx.width.
        let theme = OmarchyTheme::default();
        let pad = (spacing::XL * theme.spacing_scale * theme.font_scale).round();
        let xs = (spacing::XS * theme.spacing_scale * theme.font_scale).round();
        let inner_w = 647.0 - 2.0 * pad - 2.0;
        let labels = ["ALERTS OFF", "QUIET 22–08 OFF", "Antigravity ●", "Claude ●"];
        let total: f32 = labels.iter().map(|l| estimate_tag_width(&theme, l)).sum::<f32>()
            + xs * (labels.len() - 1) as f32;
        assert!(
            total <= inner_w,
            "chips total width {total} should fit in single row inner_w={inner_w}"
        );
    }
}
