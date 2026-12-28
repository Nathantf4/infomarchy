//! Session INSPECTOR modal (UI_SPEC §5.1, `InfoView.qml:3405-3528`):
//! Centered card-styled modal (no scrim): full session metadata, workspace
//! 1..=10 buttons (current highlighted & disabled, click moves window silently),
//! FOCUS WINDOW, ATTACH (`claude attach`), OPEN PROJECT TERMINAL,
//! PREVIEWS ON/OFF toggle, COPY ID / COPY CWD, STOP SESSION / END PROCESS
//! with 4-second second-click CONFIRM state machine.

use iced::widget::{column, container, mouse_area, row, space, text};
use iced::{Alignment, Border, Element, Length};
use infomarchy_core::session::AiSession;
use infomarchy_core::theme::{font, spacing};
use infomarchy_core::ActionRequest;

use super::preview::PreviewUi;
use super::{
    action_tag, background_attach_id, can_end_process, can_open_project, can_stop_session,
    display_path, display_title, estimate_tag_width, focus_session_effect, format_bytes,
    format_dur, is_valid_address, provider_label, session_host_detail, wrap_flow,
};
use crate::common::{color, Effect, ViewCtx};
use crate::widgets::elide::{elide_middle, elide_right};
use crate::widgets::{status_dot, MONO, MONO_BOLD};

/// Auto-disarm timeout for STOP SESSION / END PROCESS confirmation (ms).
pub const CONFIRM_TIMEOUT_MS: i64 = 4_000;

/// Stable target key so rosters sharing one pid (e.g. Grok Bot) re-resolve to
/// the exact member across snapshots (`InfoView.liveInspectedSession`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectorTarget {
    pub pid: i32,
    pub provider: String,
    pub session: String,
}

#[derive(Debug, Default, Clone)]
pub struct InspectorUi {
    /// Pid of the inspected session (kept public for shell compatibility).
    pub open: Option<i32>,
    /// Enriched `(pid, provider, session)` target for multi-member pid resolution.
    pub target: Option<InspectorTarget>,
    /// Legacy boolean mirror of stop-armed state.
    pub confirm_stop: bool,
    /// Epoch ms when `STOP SESSION` was armed (auto-disarms after 4 s).
    pub armed_stop_ms: Option<i64>,
    /// Epoch ms when `END PROCESS` was armed (auto-disarms after 4 s).
    pub armed_end_ms: Option<i64>,
    /// Transient feedback in footer (e.g. `"copied session id"`).
    pub status_hint: Option<String>,
}

impl InspectorUi {
    pub fn is_open(&self) -> bool {
        self.open.is_some() || self.target.is_some()
    }

    pub fn open_pid(&mut self, pid: i32) {
        self.open = Some(pid);
        self.target = None;
        self.disarm();
        self.status_hint = None;
    }

    pub fn open_session(&mut self, s: &AiSession) {
        self.open = Some(s.pid);
        self.target = Some(InspectorTarget {
            pid: s.pid,
            provider: s.provider.clone(),
            session: s.session.clone(),
        });
        self.disarm();
        self.status_hint = None;
    }

    pub fn close(&mut self) -> bool {
        let was_open = self.is_open();
        self.open = None;
        self.target = None;
        self.disarm();
        self.status_hint = None;
        was_open
    }

    pub fn disarm(&mut self) {
        self.confirm_stop = false;
        self.armed_stop_ms = None;
        self.armed_end_ms = None;
    }

    pub fn is_stop_armed(&self, now_ms: i64) -> bool {
        self.armed_stop_ms.is_some_and(|t| now_ms >= t && now_ms - t < CONFIRM_TIMEOUT_MS)
    }

    pub fn is_end_armed(&self, now_ms: i64) -> bool {
        self.armed_end_ms.is_some_and(|t| now_ms >= t && now_ms - t < CONFIRM_TIMEOUT_MS)
    }

    pub fn has_armed_confirm(&self, now_ms: i64) -> bool {
        self.is_stop_armed(now_ms) || self.is_end_armed(now_ms)
    }
}

/// Re-resolve the inspected session against the latest snapshot (`liveInspectedSession`).
/// Matches `pid + provider + session`, falling back to `pid + provider`, or `open` pid.
pub fn resolve_session<'a>(ui: &InspectorUi, sessions: &'a [AiSession]) -> Option<&'a AiSession> {
    if let Some(t) = &ui.target {
        let mut fallback: Option<&'a AiSession> = None;
        for s in sessions {
            if s.pid != t.pid || s.provider != t.provider {
                continue;
            }
            if s.session == t.session {
                return Some(s);
            }
            if fallback.is_none() {
                fallback = Some(s);
            }
        }
        return fallback;
    }
    let pid = ui.open?;
    sessions.iter().find(|s| s.pid == pid)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Close,
    FocusWindow,
    OpenTerminal,
    Attach,
    TogglePreviews,
    MoveWorkspace(u32),
    StopClick,
    EndClick,
    CopyId,
    CopyCwd,
    SwallowClick,
}

pub fn update(
    ui: &mut InspectorUi,
    preview: &mut PreviewUi,
    msg: Msg,
    ctx: &ViewCtx<'_>,
) -> Effect {
    match msg {
        Msg::SwallowClick => Effect::None,
        Msg::Close => {
            ui.close();
            Effect::None
        }
        Msg::TogglePreviews => {
            if ctx.privacy {
                preview.enabled = false;
                preview.clear_all();
            } else {
                preview.enabled = !preview.enabled;
                if !preview.enabled {
                    preview.clear_all();
                }
            }
            Effect::None
        }
        Msg::FocusWindow => {
            let Some(s) = resolve_session(ui, &ctx.snapshot.ai.sessions) else {
                ui.close();
                return Effect::None;
            };
            let eff = focus_session_effect(s);
            ui.close();
            Effect::batch([eff, Effect::CloseOverlay])
        }
        Msg::OpenTerminal => {
            let Some(s) = resolve_session(ui, &ctx.snapshot.ai.sessions) else {
                ui.close();
                return Effect::None;
            };
            if !can_open_project(&s.cwd) {
                return Effect::None;
            }
            let path = s.cwd.clone();
            ui.close();
            Effect::Action(ActionRequest::OpenPath { path })
        }
        Msg::Attach => {
            let Some(s) = resolve_session(ui, &ctx.snapshot.ai.sessions) else {
                ui.close();
                return Effect::None;
            };
            let Some(attach_id) = background_attach_id(s) else {
                return Effect::None;
            };
            ui.close();
            Effect::Action(ActionRequest::AttachSession { attach_id })
        }
        Msg::MoveWorkspace(workspace) => {
            if !(1..=10).contains(&workspace) {
                return Effect::None;
            }
            let Some(s) = resolve_session(ui, &ctx.snapshot.ai.sessions) else {
                ui.close();
                return Effect::None;
            };
            let Some(w) = &s.window else {
                return Effect::None;
            };
            if !is_valid_address(&w.address) || w.workspace == workspace as i32 {
                return Effect::None;
            }
            let address = w.address.clone();
            ui.close();
            Effect::Action(ActionRequest::MoveWindowToWorkspace { address, workspace })
        }
        Msg::StopClick => {
            let Some(s) = resolve_session(ui, &ctx.snapshot.ai.sessions) else {
                ui.close();
                return Effect::None;
            };
            if !can_stop_session(s) {
                return Effect::None;
            }
            if ui.is_stop_armed(ctx.now_ms) {
                let req = ActionRequest::StopSession {
                    provider: s.provider.clone(),
                    pid: s.pid,
                    started_at: s.started_at,
                };
                ui.close();
                Effect::Action(req)
            } else {
                ui.armed_stop_ms = Some(ctx.now_ms);
                ui.armed_end_ms = None;
                ui.confirm_stop = true;
                Effect::None
            }
        }
        Msg::EndClick => {
            let Some(s) = resolve_session(ui, &ctx.snapshot.ai.sessions) else {
                ui.close();
                return Effect::None;
            };
            if can_stop_session(s) || !s.stale || !can_end_process(s) {
                return Effect::None;
            }
            if ui.is_end_armed(ctx.now_ms) {
                let req = ActionRequest::EndSession {
                    provider: s.provider.clone(),
                    pid: s.pid,
                    started_at: s.started_at,
                };
                ui.close();
                Effect::Action(req)
            } else {
                ui.armed_end_ms = Some(ctx.now_ms);
                ui.armed_stop_ms = None;
                ui.confirm_stop = false;
                Effect::None
            }
        }
        Msg::CopyId => {
            let Some(s) = resolve_session(ui, &ctx.snapshot.ai.sessions) else {
                return Effect::None;
            };
            if s.session.is_empty() {
                return Effect::None;
            }
            ui.status_hint = Some("copied session id".into());
            Effect::Action(ActionRequest::CopyText { text: s.session.clone() })
        }
        Msg::CopyCwd => {
            let Some(s) = resolve_session(ui, &ctx.snapshot.ai.sessions) else {
                return Effect::None;
            };
            if s.cwd.is_empty() {
                return Effect::None;
            }
            ui.status_hint = Some("copied cwd".into());
            Effect::Action(ActionRequest::CopyText { text: s.cwd.clone() })
        }
    }
}

/// Format the resource summary line inside the inspector (`—` when unavailable).
pub fn inspector_resource_line(s: &AiSession) -> String {
    match &s.resources {
        Some(r) => {
            let cpu = if r.cpu_pct.is_finite() { format!("{:.1}%", r.cpu_pct) } else { "—".into() };
            let mut line = format!(
                "CPU {cpu}   ·   RAM {}   ·   {} PROCESSES",
                format_bytes(r.rss),
                r.processes
            );
            if let Some(gpu) = r.gpu_memory.filter(|&g| g > 0) {
                line.push_str(&format!("   ·   GPU {}", format_bytes(gpu)));
            }
            line
        }
        None => "CPU —   ·   RAM —   ·   — PROCESSES".into(),
    }
}

/// Format the workspace / session-id / git metadata row inside the inspector.
pub fn inspector_meta_line(s: &AiSession) -> String {
    let ws = s.window.as_ref().filter(|w| w.workspace > 0).map_or_else(
        || "workspace —".into(),
        |w| format!("workspace {}", w.workspace),
    );
    let mut parts = vec![ws];
    if !s.session.is_empty() {
        let short: String = s.session.chars().take(13).collect();
        parts.push(format!("session {short}…"));
    }
    if let Some(g) = &s.git {
        let mut git_s = format!(
            "git {} · {}",
            g.branch,
            if g.dirty > 0 { format!("{} changed", g.dirty) } else { "clean".into() }
        );
        if g.conflicts > 0 {
            git_s.push_str(&format!(" · {} conflicts", g.conflicts));
        }
        parts.push(git_s);
    }
    parts.join("   ·   ")
}

pub fn view<'a>(
    ui: &'a InspectorUi,
    preview: &'a PreviewUi,
    ctx: ViewCtx<'a>,
) -> Option<Element<'a, Msg>> {
    let s = resolve_session(ui, &ctx.snapshot.ai.sessions)?;
    let fs = ctx.theme.font_scale;
    let gap = ctx.sp(spacing::LG);
    let pad = ctx.sp(spacing::XL);
    let md = ctx.sp(spacing::MD);
    let xs = ctx.sp(spacing::XS);

    let max_w = (620.0 * fs).round();
    let modal_w = if ctx.width > 0.0 { (ctx.width - 4.0 * gap).min(max_w).max(260.0) } else { max_w };
    let inner_w = (modal_w - 2.0 * pad - 2.0).max(200.0);

    let tone = ctx.theme.provider_color(&s.provider);
    let caption_px = ctx.px(font::CAPTION);
    let body_small_px = ctx.px(font::BODY_SMALL);
    let subtitle_px = ctx.px(font::SUBTITLE);

    // Header: 9×9 dot · "<Provider> SESSION" · spacer · "<dur> · pid N" · CLOSE
    let header = row![
        status_dot(tone, 9.0),
        text(format!("{} SESSION", provider_label(&s.provider)))
            .font(MONO_BOLD)
            .size(subtitle_px)
            .color(color(tone)),
        space::horizontal(),
        text(format!("{} · pid {}", format_dur(s.uptime_sec), s.pid))
            .font(MONO)
            .size(caption_px)
            .color(color(ctx.theme.text_dim())),
        action_tag(ctx.theme, "CLOSE", ctx.theme.text_dim(), 1.0, None, false, Some(Msg::Close)),
    ]
    .spacing(md)
    .align_y(Alignment::Center);

    let cwd_raw = display_path(&s.cwd, ctx.privacy);
    let cwd_shown = if cwd_raw.is_empty() {
        "unknown project".into()
    } else {
        elide_middle(&cwd_raw, inner_w, subtitle_px)
    };
    let title_raw = s
        .window
        .as_ref()
        .map(|w| display_title(&w.title, ctx.privacy))
        .unwrap_or_default();
    let title_shown = if title_raw.is_empty() {
        "no window title".into()
    } else {
        elide_right(&title_raw, inner_w, body_small_px)
    };

    let mut body = column![
        header,
        text(cwd_shown).font(MONO).size(subtitle_px).color(color(ctx.theme.foreground)),
        text(title_shown).font(MONO).size(body_small_px).color(color(ctx.theme.text_dim())),
    ]
    .spacing(md)
    .width(Length::Fill);

    if !s.hosts.is_empty() {
        let host_line = elide_right(&session_host_detail(s), inner_w, body_small_px);
        body = body.push(text(host_line).font(MONO).size(body_small_px).color(color(tone)));
    }

    let res_line = elide_right(&inspector_resource_line(s), inner_w, body_small_px);
    body = body.push(text(res_line).font(MONO).size(body_small_px).color(color(ctx.theme.text_dim())));

    let meta_col = if s.git.as_ref().is_some_and(|g| g.conflicts > 0) {
        ctx.theme.red
    } else {
        ctx.theme.text_dim()
    };
    body = body.push(
        text(inspector_meta_line(s))
            .font(MONO)
            .size(body_small_px)
            .color(color(meta_col)),
    );

    // MOVE TO WORKSPACE 1..=10 (only when window has an address)
    if let Some(w) = &s.window
        && !w.address.is_empty()
    {
        let mut ws_chips = Vec::with_capacity(10);
        for num in 1u32..=10 {
            let label = num.to_string();
            let current = w.workspace == num as i32;
            let chip_tone = if current { tone } else { ctx.theme.text_dim() };
            let op = if current { 1.0 } else { 0.72 };
            let msg = (!current).then_some(Msg::MoveWorkspace(num));
            ws_chips.push((
                estimate_tag_width(ctx.theme, &label),
                action_tag(ctx.theme, &label, chip_tone, op, None, false, msg),
            ));
        }
        let ws_section = column![
            text("MOVE TO WORKSPACE")
                .font(MONO_BOLD)
                .size(caption_px)
                .color(color(ctx.theme.text_faint())),
            wrap_flow(ws_chips, inner_w, xs, xs),
        ]
        .spacing(xs);
        body = body.push(ws_section);
    }

    // Action buttons row (Flow-wrapped so everything fits cleanly)
    let mut actions: Vec<(f32, Element<'a, Msg>)> = Vec::new();
    let has_window = s.window.as_ref().is_some_and(|w| !w.address.is_empty());
    if has_window {
        let lbl = "FOCUS WINDOW";
        actions.push((
            estimate_tag_width(ctx.theme, lbl),
            action_tag(ctx.theme, lbl, tone, 1.0, None, false, Some(Msg::FocusWindow)),
        ));
    } else if background_attach_id(s).is_some() {
        let lbl = "ATTACH";
        actions.push((
            estimate_tag_width(ctx.theme, lbl),
            action_tag(ctx.theme, lbl, tone, 1.0, None, false, Some(Msg::Attach)),
        ));
    }
    if can_open_project(&s.cwd) {
        let lbl = "OPEN PROJECT TERMINAL";
        actions.push((
            estimate_tag_width(ctx.theme, lbl),
            action_tag(ctx.theme, lbl, ctx.theme.green, 1.0, None, false, Some(Msg::OpenTerminal)),
        ));
    }
    if !ctx.privacy {
        let (lbl, c) = if preview.enabled {
            ("PREVIEWS ON", ctx.theme.green)
        } else {
            ("PREVIEWS OFF", ctx.theme.text_faint())
        };
        actions.push((
            estimate_tag_width(ctx.theme, lbl),
            action_tag(ctx.theme, lbl, c, 1.0, None, false, Some(Msg::TogglePreviews)),
        ));
    }
    if !s.session.is_empty() {
        let lbl = "COPY ID";
        actions.push((
            estimate_tag_width(ctx.theme, lbl),
            action_tag(ctx.theme, lbl, ctx.theme.cyan, 1.0, None, false, Some(Msg::CopyId)),
        ));
    }
    if !s.cwd.is_empty() {
        let lbl = "COPY CWD";
        actions.push((
            estimate_tag_width(ctx.theme, lbl),
            action_tag(ctx.theme, lbl, ctx.theme.cyan, 1.0, None, false, Some(Msg::CopyCwd)),
        ));
    }
    if can_stop_session(s) {
        let armed = ui.is_stop_armed(ctx.now_ms);
        let (lbl, c) = if armed {
            ("CONFIRM STOP", ctx.theme.red)
        } else {
            ("STOP SESSION", ctx.theme.yellow)
        };
        actions.push((
            estimate_tag_width(ctx.theme, lbl),
            action_tag(ctx.theme, lbl, c, 1.0, None, false, Some(Msg::StopClick)),
        ));
    } else if s.stale && can_end_process(s) {
        let armed = ui.is_end_armed(ctx.now_ms);
        let (lbl, c) = if armed {
            ("CONFIRM END (SIGTERM)", ctx.theme.red)
        } else {
            ("END PROCESS", ctx.theme.yellow)
        };
        actions.push((
            estimate_tag_width(ctx.theme, lbl),
            action_tag(ctx.theme, lbl, c, 1.0, None, false, Some(Msg::EndClick)),
        ));
    }

    body = body.push(wrap_flow(actions, inner_w, md, xs));

    let footer_hint = ui.status_hint.as_deref().unwrap_or("right-click another card to inspect");
    body = body.push(
        row![
            space::horizontal(),
            text(footer_hint.to_owned())
                .font(MONO)
                .size(caption_px)
                .color(color(ctx.theme.text_faint())),
        ]
        .width(Length::Fill),
    );

    let bg = color(ctx.theme.modal_bg());
    let border = color(tone.alpha(0.8));
    let radius = ctx.theme.radius;
    let panel = container(body)
        .padding(pad)
        .width(Length::Fixed(modal_w))
        .clip(true)
        .style(move |_t| container::Style {
            background: Some(bg.into()),
            border: Border { color: border, width: 1.0, radius: radius.into() },
            ..Default::default()
        });

    Some(
        mouse_area(panel)
            .on_press(Msg::SwallowClick)
            .on_right_press(Msg::SwallowClick)
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use infomarchy_core::session::{HostKind, SessionHost, WindowRef};
    use infomarchy_core::{DashboardSettings, OmarchyTheme, Snapshot};

    fn make_ctx<'a>(
        snap: &'a Snapshot,
        settings: &'a DashboardSettings,
        theme: &'a OmarchyTheme,
        now_ms: i64,
    ) -> ViewCtx<'a> {
        ViewCtx {
            snapshot: snap,
            settings,
            theme,
            privacy: false,
            keyboard_available: true,
            now_ms,
            anim: Instant::now(),
            width: 1200.0,
            project_filter: None,
            selected_pid: None,
        }
    }

    #[test]
    fn resolves_shared_pid_roster_to_exact_member() {
        let rows = vec![
            AiSession { pid: 42, provider: "grok-bot".into(), session: "bot-a".into(), project: "news".into(), ..Default::default() },
            AiSession { pid: 42, provider: "grok-bot".into(), session: "bot-b".into(), project: "recipes".into(), ..Default::default() },
        ];
        let mut ui = InspectorUi::default();
        ui.open_session(&rows[1]);
        assert_eq!(resolve_session(&ui, &rows).unwrap().project, "recipes");

        // Fallback on pid+provider when session id changed/missing
        ui.target = Some(InspectorTarget { pid: 42, provider: "grok-bot".into(), session: String::new() });
        assert_eq!(resolve_session(&ui, &rows).unwrap().project, "news");

        // Returns None once gone
        ui.target = Some(InspectorTarget { pid: 7, provider: "claude".into(), session: String::new() });
        assert!(resolve_session(&ui, &rows).is_none());
    }

    #[test]
    fn stop_confirm_requires_second_click_within_four_seconds() {
        let mut snap = Snapshot::default();
        snap.ai.sessions.push(AiSession {
            provider: "claude".into(),
            pid: 500,
            started_at: 100,
            job_id: "job_12345678".into(),
            hosts: vec![SessionHost { kind: HostKind::Background, attach_id: Some("att_12345678".into()), ..Default::default() }],
            ..Default::default()
        });
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let mut ui = InspectorUi::default();
        let mut preview = PreviewUi::default();
        ui.open_session(&snap.ai.sessions[0]);

        // First click arms
        assert_eq!(
            update(&mut ui, &mut preview, Msg::StopClick, &make_ctx(&snap, &settings, &theme, 10_000)),
            Effect::None
        );
        assert!(ui.is_stop_armed(10_000));
        assert!(ui.is_stop_armed(13_999));
        // Auto-disarms at 4000 ms
        assert!(!ui.is_stop_armed(14_000));

        // Clicking after timeout re-arms instead of firing
        assert_eq!(
            update(&mut ui, &mut preview, Msg::StopClick, &make_ctx(&snap, &settings, &theme, 14_000)),
            Effect::None
        );
        assert!(ui.is_stop_armed(14_000));

        // Second click within 4 s executes and closes inspector
        assert_eq!(
            update(&mut ui, &mut preview, Msg::StopClick, &make_ctx(&snap, &settings, &theme, 16_500)),
            Effect::Action(ActionRequest::StopSession { provider: "claude".into(), pid: 500, started_at: 100 })
        );
        assert!(!ui.is_open());
    }

    #[test]
    fn end_process_confirm_only_for_stale_and_auto_disarms() {
        let mut snap = Snapshot::default();
        snap.ai.sessions.push(AiSession {
            provider: "codex".into(),
            pid: 777,
            started_at: 200,
            stale: true,
            ..Default::default()
        });
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let mut ui = InspectorUi::default();
        let mut preview = PreviewUi::default();
        ui.open_session(&snap.ai.sessions[0]);

        assert_eq!(
            update(&mut ui, &mut preview, Msg::EndClick, &make_ctx(&snap, &settings, &theme, 5_000)),
            Effect::None
        );
        assert!(ui.is_end_armed(8_999));
        assert!(!ui.is_end_armed(9_000));
        assert_eq!(
            update(&mut ui, &mut preview, Msg::EndClick, &make_ctx(&snap, &settings, &theme, 7_000)),
            Effect::Action(ActionRequest::EndSession { provider: "codex".into(), pid: 777, started_at: 200 })
        );
        assert!(!ui.is_open());
    }

    #[test]
    fn move_workspace_and_copy_and_attach_actions() {
        let mut snap = Snapshot::default();
        snap.ai.sessions.push(AiSession {
            provider: "claude".into(),
            pid: 99,
            cwd: "~/Code/atlas".into(),
            session: "sess_1234567890abcd".into(),
            window: Some(WindowRef { address: "0xdeadbeef".into(), title: "t".into(), class: "c".into(), workspace: 2 }),
            ..Default::default()
        });
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let mut ui = InspectorUi::default();
        let mut preview = PreviewUi::default();
        ui.open_session(&snap.ai.sessions[0]);

        // Copy ID and CWD keep modal open and copy raw values
        assert_eq!(
            update(&mut ui, &mut preview, Msg::CopyId, &make_ctx(&snap, &settings, &theme, 1000)),
            Effect::Action(ActionRequest::CopyText { text: "sess_1234567890abcd".into() })
        );
        assert_eq!(
            update(&mut ui, &mut preview, Msg::CopyCwd, &make_ctx(&snap, &settings, &theme, 1000)),
            Effect::Action(ActionRequest::CopyText { text: "~/Code/atlas".into() })
        );

        // Moving to current workspace (2) is a no-op
        assert_eq!(
            update(&mut ui, &mut preview, Msg::MoveWorkspace(2), &make_ctx(&snap, &settings, &theme, 1000)),
            Effect::None
        );
        // Moving to workspace 5 dispatches MoveWindowToWorkspace and closes modal
        assert_eq!(
            update(&mut ui, &mut preview, Msg::MoveWorkspace(5), &make_ctx(&snap, &settings, &theme, 1000)),
            Effect::Action(ActionRequest::MoveWindowToWorkspace { address: "0xdeadbeef".into(), workspace: 5 })
        );
        assert!(!ui.is_open());
    }

    #[test]
    fn inspector_resource_and_meta_lines_handle_missing_and_full_data() {
        let bare = AiSession { pid: 10, ..Default::default() };
        assert_eq!(inspector_resource_line(&bare), "CPU —   ·   RAM —   ·   — PROCESSES");
        assert_eq!(inspector_meta_line(&bare), "workspace —");

        let rich = AiSession {
            pid: 10,
            session: "1234567890abcdef".into(),
            window: Some(WindowRef { address: "0x1".into(), workspace: 4, ..Default::default() }),
            resources: Some(infomarchy_core::session::SessionResources {
                cpu_pct: 42.5,
                rss: 1024 * 1024 * 512,
                processes: 3,
                gpu_memory: Some(1024 * 1024 * 1024),
            }),
            git: Some(infomarchy_core::session::GitState {
                branch: "main".into(),
                dirty: 2,
                conflicts: 1,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            inspector_resource_line(&rich),
            "CPU 42.5%   ·   RAM 512M   ·   3 PROCESSES   ·   GPU 1.0G"
        );
        assert_eq!(
            inspector_meta_line(&rich),
            "workspace 4   ·   session 1234567890abc…   ·   git main · 2 changed · 1 conflicts"
        );
    }

    #[test]
    fn toggle_previews_clears_cache_when_disabled() {
        let snap = Snapshot::default();
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let mut ui = InspectorUi::default();
        let mut preview = PreviewUi::default();
        preview.cache.insert("0x1".into(), std::path::PathBuf::from("/tmp/p.png"));
        assert!(preview.enabled);
        update(&mut ui, &mut preview, Msg::TogglePreviews, &make_ctx(&snap, &settings, &theme, 1000));
        assert!(!preview.enabled);
        assert!(preview.cache.is_empty());
    }
}
