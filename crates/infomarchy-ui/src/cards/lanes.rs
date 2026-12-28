//! HEADLESS LANES (Rust extension, UI_SPEC §5.13; section `lanes`, default off):
//! Shows local headless agents (`claude -p`, `codex exec`, ...) plus upstairs
//! `jobStats` rows in the same visual language as RECENT TASKS.
//! Left click focuses/attaches; right click opens the Session Inspector.

use iced::widget::{column, container, mouse_area, row, text};
use iced::{mouse, Alignment, Border, Element, Length};
use infomarchy_core::theme::{font, spacing};

use super::inspector::InspectorUi;
use super::{
    action_tag, busy_dot_alpha, display_path, estimate_tag_width, focus_session_effect, format_ago,
    format_bytes, provider_label,
};
use crate::common::{color, Effect, ViewCtx};
use crate::widgets::elide::{elide_left, elide_middle};
use crate::widgets::{card, status_dot, MONO};

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Focus { pid: i32 },
    Inspect { pid: i32 },
}

pub fn update(inspector: &mut InspectorUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::Focus { pid } => ctx
            .snapshot
            .ai
            .sessions
            .iter()
            .find(|s| s.pid == pid)
            .map_or(Effect::None, |s| {
                let eff = focus_session_effect(s);
                if eff == Effect::None {
                    Effect::None
                } else {
                    Effect::batch([eff, Effect::CloseOverlay])
                }
            }),
        Msg::Inspect { pid } => {
            if let Some(s) = ctx.snapshot.ai.sessions.iter().find(|s| s.pid == pid) {
                inspector.open_session(s);
            } else {
                inspector.open_pid(pid);
            }
            Effect::None
        }
    }
}

pub fn lanes_hint(local_count: usize, upstairs_count: usize) -> String {
    if upstairs_count > 0 {
        format!("{local_count} running · {upstairs_count} upstairs")
    } else {
        format!("{local_count} running")
    }
}

pub fn view<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let local = ctx.snapshot.ai.headless_lanes();
    let upstairs_jobs = ctx
        .snapshot
        .upstairs
        .as_ref()
        .and_then(|u| u.stats.job_stats.as_ref())
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let hint = lanes_hint(local.len(), upstairs_jobs.len());
    let pad = ctx.sp(spacing::XL);
    let sm = ctx.sp(spacing::SM);
    let xs = ctx.sp(spacing::XS);
    let inner_w = (ctx.width - 2.0 * pad - 2.0).max(160.0);
    let caption_px = ctx.px(font::CAPTION);
    let body_small_px = ctx.px(font::BODY_SMALL);
    let radius = ctx.theme.radius;

    if local.is_empty() && upstairs_jobs.is_empty() {
        return card(
            ctx.theme,
            "HEADLESS LANES",
            &hint,
            text("no headless lanes running")
                .font(MONO)
                .size(body_small_px)
                .color(color(ctx.theme.text_faint()))
                .into(),
        );
    }

    let mut rows = column![].spacing(xs).width(Length::Fill);

    for lane in local {
        let tone = ctx.theme.provider_color(&lane.provider);
        let prov_lbl = provider_label(&lane.provider);
        let prov_w = estimate_tag_width(ctx.theme, &prov_lbl);
        let stats = format!("cpu {:.0}% · {}", lane.cpu_pct, format_bytes(lane.rss));
        let age = format_ago(lane.activity_at.max(lane.started_at), ctx.now_ms);
        let meta_w = (stats.len() + age.len() + 4) as f32 * caption_px * 0.6;
        let cwd_w = (inner_w - prov_w - meta_w - 36.0).max(40.0);
        let cwd_shown = elide_left(&display_path(&lane.cwd, ctx.privacy), cwd_w, body_small_px);

        let dot = status_dot(tone.alpha(busy_dot_alpha(ctx.anim, lane.busy)), 8.0);
        let r = row![
            dot,
            action_tag(ctx.theme, &prov_lbl, tone, 1.0, None, false, None),
            text(cwd_shown)
                .font(MONO)
                .size(body_small_px)
                .color(color(ctx.theme.foreground))
                .width(Length::Fill),
            text(stats).font(MONO).size(caption_px).color(color(ctx.theme.text_dim())),
            text(age).font(MONO).size(caption_px).color(color(ctx.theme.text_faint())),
        ]
        .spacing(sm)
        .align_y(Alignment::Center);

        let bg = color(tone.alpha(0.06));
        let border = color(tone.alpha(0.22));
        let row_box = container(r)
            .padding([xs, sm])
            .width(Length::Fill)
            .style(move |_t| container::Style {
                background: Some(bg.into()),
                border: Border { color: border, width: 1.0, radius: radius.into() },
                ..Default::default()
            });

        rows = rows.push(
            mouse_area(row_box)
                .on_press(Msg::Focus { pid: lane.pid })
                .on_right_press(Msg::Inspect { pid: lane.pid })
                .interaction(mouse::Interaction::Pointer),
        );
    }

    for job in upstairs_jobs {
        let lbl = format!("{} → {}", job.session, job.lane);
        let mut meta = Vec::new();
        if let Some(cpu) = job.cpu_pct {
            meta.push(format!("cpu {:.0}%", cpu));
        }
        if let Some(rss) = job.rss {
            meta.push(format!("rss {}", format_bytes(rss)));
        }
        if let Some(proc_n) = job.proc {
            meta.push(format!("{proc_n} proc"));
        }
        let stats = meta.join(" · ");
        let tag_w = estimate_tag_width(ctx.theme, "UPSTAIRS");
        let stats_w = stats.len() as f32 * caption_px * 0.6;
        let lbl_w = (inner_w - tag_w - stats_w - 28.0).max(40.0);

        let r = row![
            action_tag(ctx.theme, "UPSTAIRS", ctx.theme.cyan, 1.0, None, false, None),
            text(elide_middle(&lbl, lbl_w, caption_px))
                .font(MONO)
                .size(caption_px)
                .color(color(ctx.theme.foreground))
                .width(Length::Fill),
            text(stats).font(MONO).size(caption_px).color(color(ctx.theme.text_faint())),
        ]
        .spacing(sm)
        .align_y(Alignment::Center);

        let bg = color(ctx.theme.cyan.alpha(0.05));
        let border = color(ctx.theme.cyan.alpha(0.20));
        rows = rows.push(
            container(r)
                .padding([xs, sm])
                .width(Length::Fill)
                .style(move |_t| container::Style {
                    background: Some(bg.into()),
                    border: Border { color: border, width: 1.0, radius: radius.into() },
                    ..Default::default()
                }),
        );
    }

    card(ctx.theme, "HEADLESS LANES", &hint, rows.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use infomarchy_core::session::{AiSession, WindowRef};
    use infomarchy_core::{ActionRequest, DashboardSettings, OmarchyTheme, Snapshot};

    #[test]
    fn lanes_hint_formats_local_and_upstairs_counts() {
        assert_eq!(lanes_hint(2, 0), "2 running");
        assert_eq!(lanes_hint(1, 3), "1 running · 3 upstairs");
    }

    #[test]
    fn lanes_click_focuses_and_right_click_opens_inspector() {
        let mut snap = Snapshot::default();
        snap.ai.sessions.push(AiSession {
            provider: "claude".into(),
            pid: 321,
            started_at: 50,
            headless: true,
            window: Some(WindowRef { address: "0x12".into(), ..Default::default() }),
            ..Default::default()
        });
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let ctx = ViewCtx {
            snapshot: &snap,
            settings: &settings,
            theme: &theme,
            privacy: false,
            keyboard_available: true,
            now_ms: 1000,
            anim: Instant::now(),
            width: 400.0,
            project_filter: None,
            selected_pid: None,
        };
        let mut inspector = InspectorUi::default();
        assert_eq!(
            update(&mut inspector, Msg::Focus { pid: 321 }, &ctx),
            Effect::Batch(vec![
                Effect::Action(ActionRequest::FocusSession {
                    provider: "claude".into(),
                    pid: 321,
                    started_at: 50,
                }),
                Effect::CloseOverlay,
            ])
        );
        update(&mut inspector, Msg::Inspect { pid: 321 }, &ctx);
        assert_eq!(inspector.open, Some(321));
    }
}
