//! LIVE AI SESSIONS (UI_SPEC §5.1):
//! Provider-tinted session cards in a computed wrap grid (`normal` vs `dense` >8),
//! pulsing busy dot, provider disclosure caret `▴`/`▾` for per-provider quiet
//! grouping, STALE · idle Nh tag, host/git/resource counters, 2-line (1 in dense)
//! privacy-masked topic synopsis, keyboard ring (J/K/Enter), hover blurred preview,
//! left = focus/attach, right = inspect.

use iced::widget::{column, container, image, mouse_area, row, space, text, Stack};
use iced::{mouse, Alignment, Border, ContentFit, Element, Length};
use infomarchy_core::session::{AiSession, HostKind};
use infomarchy_core::theme::{font, spacing};
use infomarchy_core::DashboardSettings;

use super::inspector::InspectorUi;
use super::preview::PreviewUi;
use super::quiet::{
    build_session_list, is_valid_provider_key, member_limit, session_activity_at,
    SessionDisplayItem, SessionGroup, SessionListView,
};
use super::{
    action_tag, basename, busy_dot_alpha, display_path, display_title, display_topic,
    focus_session_effect, format_bytes, format_dur, is_session_focusable, provider_label,
    session_host_label,
};
use crate::common::{color, Effect, SettingsChange, ViewCtx};
use crate::widgets::elide::{elide_middle, elide_right, ADVANCE_EM};
use crate::widgets::{card, status_dot, MONO, MONO_BOLD};

#[derive(Debug, Default, Clone)]
pub struct SessionsUi {
    pub hovered: Option<i32>,
    pub hovered_key: Option<String>,
    pub hovered_provider_toggle: Option<String>,
    pub hovered_member: Option<(i32, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Focus { pid: i32 },
    Inspect { pid: i32 },
    Hover(Option<i32>),
    FocusMember { pid: i32, provider: String, session: String },
    InspectMember { pid: i32, provider: String, session: String },
    HoverCard { key: Option<String>, pid: Option<i32>, address: Option<String> },
    HoverProviderToggle(Option<String>),
    HoverMember(Option<(i32, String)>),
    ToggleGroup { provider: String },
}

pub fn update(
    ui: &mut SessionsUi,
    inspector: &mut InspectorUi,
    preview: &mut PreviewUi,
    msg: Msg,
    ctx: &ViewCtx<'_>,
) -> Effect {
    match msg {
        Msg::Hover(p) => {
            ui.hovered = p;
            if p.is_none() {
                ui.hovered_key = None;
                preview.set_hover(None, ctx.now_ms, ctx.privacy);
            }
            Effect::None
        }
        Msg::HoverCard { key, pid, address } => {
            ui.hovered = pid;
            ui.hovered_key = key;
            preview.set_hover(address, ctx.now_ms, ctx.privacy);
            Effect::None
        }
        Msg::HoverProviderToggle(p) => {
            ui.hovered_provider_toggle = p;
            Effect::None
        }
        Msg::HoverMember(m) => {
            ui.hovered_member = m;
            Effect::None
        }
        Msg::ToggleGroup { provider } => {
            let key = provider.to_ascii_lowercase();
            if !is_valid_provider_key(&key) {
                return Effect::None;
            }
            let currently_collapsed = ctx.settings.session_group_collapsed(&key);
            Effect::Settings(SettingsChange::SessionGroupCollapsed {
                id: key,
                collapsed: !currently_collapsed,
            })
        }
        Msg::Inspect { pid } => {
            if let Some(s) = ctx.snapshot.ai.sessions.iter().find(|s| s.pid == pid) {
                inspector.open_session(s);
            } else {
                inspector.open_pid(pid);
            }
            Effect::None
        }
        Msg::InspectMember { pid, provider, session } => {
            if let Some(s) = find_session(&ctx.snapshot.ai.sessions, pid, &provider, &session) {
                inspector.open_session(s);
            } else {
                inspector.open_pid(pid);
            }
            Effect::None
        }
        Msg::Focus { pid } => ctx
            .snapshot
            .ai
            .sessions
            .iter()
            .find(|s| s.pid == pid)
            .map_or(Effect::None, focus_session_effect),
        Msg::FocusMember { pid, provider, session } => {
            find_session(&ctx.snapshot.ai.sessions, pid, &provider, &session)
                .map_or(Effect::None, focus_session_effect)
        }
    }
}

fn find_session<'a>(
    sessions: &'a [AiSession],
    pid: i32,
    provider: &str,
    session_id: &str,
) -> Option<&'a AiSession> {
    sessions
        .iter()
        .find(|s| s.pid == pid && s.provider == provider && s.session == session_id)
        .or_else(|| sessions.iter().find(|s| s.pid == pid && s.provider == provider))
        .or_else(|| sessions.iter().find(|s| s.pid == pid))
}

// ---------------------------------------------------------------------------
// Flow geometry, hint & empty-state logic (InfoView.qml parity, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlowLayout {
    pub dense: bool,
    pub target_columns: usize,
    pub min_card_width: f32,
    pub fitted_card_width: f32,
    pub card_width: f32,
    pub actual_columns: usize,
}

/// Exact port of `sessionFlow` sizing (`InfoView.qml:1686-1709`, tested by `info-ui.test.ts`).
pub fn compute_flow(
    visible_count: usize,
    container_width: f32,
    spacing: f32,
    font_scale: f32,
) -> FlowLayout {
    let dense = visible_count > 8;
    let target_columns = if dense {
        visible_count.div_ceil(4).clamp(6, 8)
    } else {
        visible_count.clamp(4, 6)
    };
    let min_card_width =
        ((if dense { 112.0 } else if visible_count > 4 { 150.0 } else { 210.0 }) * font_scale)
            .round();
    let avail = container_width.max(1.0);
    let fitted_card_width =
        ((avail - spacing * target_columns.saturating_sub(1) as f32) / target_columns.max(1) as f32)
            .floor();
    let card_width = min_card_width.max(fitted_card_width).min(avail);
    let actual_columns = (((avail + spacing) / (card_width + spacing)).floor() as usize).max(1);
    FlowLayout { dense, target_columns, min_card_width, fitted_card_width, card_width, actual_columns }
}

/// Card header right hint (`InfoView.qml:1675-1684`).
pub fn sessions_hint(
    all_count: usize,
    view: &SessionListView<'_>,
    settings: &DashboardSettings,
    project_filter: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if let Some(proj) = project_filter.filter(|p| !p.is_empty()) {
        parts.push(format!(
            "{} of {} running · filtered by {}",
            view.filtered.len(),
            all_count,
            basename(proj)
        ));
    } else {
        parts.push(format!("{} running", view.filtered.len()));
    }
    if view.grouped_session_count > 0 {
        parts.push(format!("{} quiet grouped", view.grouped_session_count));
    } else if view.quiet_session_count > 0 {
        parts.push(format!("{} quiet", view.quiet_session_count));
    }
    if view.hidden_quiet_count > 0 {
        parts.push(format!(
            "{} idle over {}m hidden",
            view.hidden_quiet_count, settings.session_quiet_minutes
        ));
    }
    parts.push("left focus · right inspect".into());
    if !view.groupable_providers.is_empty() {
        parts.push("▴▾ next to an agent name groups it".into());
    }
    parts.join(" · ")
}

/// Empty-state wording (`InfoView.qml:1945-1959`), first match wins.
pub fn empty_state_text(
    all_count: usize,
    view: &SessionListView<'_>,
    settings: &DashboardSettings,
    project_filter: Option<&str>,
    snapshot_ready: bool,
) -> String {
    if let Some(proj) = project_filter.filter(|p| !p.is_empty())
        && all_count > 0
    {
        return format!(
            "no sessions in {} — {} running elsewhere · clear the PROJECT chip above to see them",
            basename(proj),
            all_count
        );
    }
    if view.hidden_quiet_count > 0 {
        let s = if view.hidden_quiet_count == 1 { "" } else { "s" };
        return format!(
            "nothing active — {} session{s} idle over {}m, still running and hidden",
            view.hidden_quiet_count, settings.session_quiet_minutes
        );
    }
    if snapshot_ready {
        "no agents running — go start something".into()
    } else {
        "collecting…".into()
    }
}

/// Format the bottom pid/resource counter line (`—` when unavailable).
pub fn resource_footer_line(s: &AiSession) -> String {
    let mut parts = vec![format!("pid {}", s.pid)];
    if !s.name.is_empty() {
        parts.push(s.name.clone());
    }
    match &s.window {
        Some(w) if w.workspace > 0 => parts.push(format!("ws {}", w.workspace)),
        _ => parts.push("no window".into()),
    }
    match &s.resources {
        Some(r) => {
            let cpu = if r.cpu_pct.is_finite() { format!("{:.1}%", r.cpu_pct) } else { "—".into() };
            parts.push(format!("cpu {cpu}"));
            parts.push(format!("ram {}", format_bytes(r.rss)));
            parts.push(format!("{} proc", r.processes));
            if let Some(gpu) = r.gpu_memory.filter(|&g| g > 0) {
                parts.push(format!("gpu {}", format_bytes(gpu)));
            }
        }
        None => {
            parts.push("cpu —".into());
            parts.push("ram —".into());
            parts.push("— proc".into());
        }
    }
    parts.join(" · ")
}

/// Split a topic into at most `max_lines` monospace-bounded lines, eliding the last.
pub fn wrap_elide_lines(text_str: &str, width: f32, font_px: f32, max_lines: usize) -> String {
    if max_lines <= 1 {
        return elide_right(text_str, width, font_px);
    }
    let max_chars = crate::widgets::elide::fit_chars(width, font_px);
    if max_chars == 0 {
        return String::new();
    }
    let chars: Vec<char> = text_str.chars().collect();
    if chars.len() <= max_chars {
        return text_str.to_owned();
    }
    // Find a clean word break for line 1 if available within the second half of line 1.
    let mut split = max_chars;
    for i in (max_chars / 2..max_chars).rev() {
        if chars[i].is_whitespace() {
            split = i;
            break;
        }
    }
    let line1: String = chars[..split].iter().collect::<String>().trim_end().to_owned();
    let rest: String = chars[split..].iter().collect::<String>().trim_start().to_owned();
    if rest.is_empty() {
        return line1;
    }
    let line2 = elide_right(&rest, width, font_px);
    format!("{line1}\n{line2}")
}

fn card_key(item: &SessionDisplayItem<'_>) -> String {
    match item {
        SessionDisplayItem::Single(s) => format!("s:{}:{}:{}", s.provider, s.pid, s.session),
        SessionDisplayItem::Group(g) => format!("g:{}", g.provider),
    }
}

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

pub fn view<'a>(ui: &'a SessionsUi, preview: &'a PreviewUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let list = build_session_list(
        &ctx.snapshot.ai.sessions,
        ctx.settings,
        ctx.project_filter,
        ctx.now_ms,
    );
    let pad = ctx.sp(spacing::XL);
    let inner_w = (ctx.width - 2.0 * pad - 2.0).max(200.0);
    let hint_full = sessions_hint(
        ctx.snapshot.ai.sessions.len(),
        &list,
        ctx.settings,
        ctx.project_filter,
    );
    let hint = elide_right(
        &hint_full,
        (inner_w - 150.0 * ctx.theme.font_scale).max(80.0),
        ctx.px(font::CAPTION),
    );

    if list.visible.is_empty() {
        let msg = empty_state_text(
            ctx.snapshot.ai.sessions.len(),
            &list,
            ctx.settings,
            ctx.project_filter,
            ctx.snapshot.ts > 0,
        );
        return card(
            ctx.theme,
            "LIVE AI SESSIONS",
            &hint,
            text(msg).font(MONO).size(ctx.px(font::BODY)).color(color(ctx.theme.text_faint())).into(),
        );
    }

    let md = ctx.sp(spacing::MD);
    let flow = compute_flow(list.visible.len(), inner_w, md, ctx.theme.font_scale);
    let mut rows_col = column![].spacing(md).width(Length::Fill);

    for chunk in list.visible.chunks(flow.actual_columns) {
        let mut r = row![].spacing(md);
        for item in chunk {
            r = r.push(view_session_card(ui, preview, &list, item, flow, ctx));
        }
        rows_col = rows_col.push(r);
    }

    card(ctx.theme, "LIVE AI SESSIONS", &hint, rows_col.into())
}

fn view_session_card<'a>(
    ui: &'a SessionsUi,
    preview: &'a PreviewUi,
    list: &SessionListView<'a>,
    item: &SessionDisplayItem<'a>,
    flow: FlowLayout,
    ctx: ViewCtx<'a>,
) -> Element<'a, Msg> {
    let s = item.primary_session();
    let grouped = item.is_group();
    let provider = item.provider();
    let tone = ctx.theme.provider_color(provider);
    let key = card_key(item);
    let is_hovered = ui.hovered_key.as_deref() == Some(key.as_str());
    let is_selected = !grouped && ctx.selected_pid == Some(s.pid);
    let is_bg_host = !grouped && s.hosts.iter().any(|h| h.kind == HostKind::Background);
    let dim_factor = if is_bg_host { 0.72 } else { 1.0 };
    let busy = !grouped && s.busy;

    let card_pad = if flow.dense { ctx.sp(spacing::SM) } else { ctx.sp(spacing::LG) };
    let xs = ctx.sp(spacing::XS);
    let content_w = (flow.card_width - 2.0 * card_pad - 2.0).max(40.0);

    let caption_px = ctx.px(font::CAPTION);
    let body_small_px = ctx.px(font::BODY_SMALL);
    let body_px = ctx.px(font::BODY);
    let subtitle_px = ctx.px(font::SUBTITLE);

    // ---- Line 1: dot · provider [+ caret] · [STALE tag] · spacer · uptime / N to review ----
    let dot_alpha = busy_dot_alpha(ctx.anim, busy) * dim_factor;
    let dot = status_dot(tone.alpha(dot_alpha), 8.0);

    let toggleable = list.provider_toggleable(provider);
    let collapsed = ctx.settings.session_group_collapsed(&provider.to_ascii_lowercase());
    let caret_hovered = ui.hovered_provider_toggle.as_deref() == Some(provider);
    let prov_label = provider_label(provider);

    let mut prov_row = row![
        text(prov_label.clone()).font(MONO_BOLD).size(body_px).color(color(tone.alpha(dim_factor))),
    ]
    .spacing(xs)
    .align_y(Alignment::Center);
    if toggleable {
        let caret = if collapsed { "▾" } else { "▴" };
        let caret_col = if caret_hovered { tone } else { ctx.theme.text_faint() };
        prov_row = prov_row.push(text(caret).font(MONO).size(caption_px).color(color(caret_col)));
    }
    let provider_widget: Element<'a, Msg> = if toggleable {
        mouse_area(prov_row)
            .on_press(Msg::ToggleGroup { provider: provider.to_owned() })
            .on_enter(Msg::HoverProviderToggle(Some(provider.to_owned())))
            .on_exit(Msg::HoverProviderToggle(None))
            .interaction(mouse::Interaction::Pointer)
            .into()
    } else {
        prov_row.into()
    };

    let (right_label, right_col, right_bold) = match item {
        SessionDisplayItem::Group(g) if g.review > 0 => {
            (format!("{} to review", g.review), ctx.theme.yellow, true)
        }
        _ => (format_dur(s.uptime_sec), ctx.theme.text_faint(), false),
    };

    let mut line1 = row![dot, provider_widget].spacing(xs).align_y(Alignment::Center);
    if !grouped && s.stale {
        let idle_sec = if s.idle_since > 0 { ((ctx.now_ms - s.idle_since).max(0) as f64) / 1000.0 } else { 0.0 };
        let stale_str = format!("STALE · idle {}", format_dur(idle_sec));
        let prov_w = prov_label.chars().count() as f32 * body_px * ADVANCE_EM + 24.0;
        let right_w = right_label.chars().count() as f32 * caption_px * ADVANCE_EM + 8.0;
        let stale_budget = (content_w - prov_w - right_w - 12.0).max(24.0);
        line1 = line1.push(action_tag(
            ctx.theme,
            &stale_str,
            ctx.theme.yellow,
            dim_factor,
            Some(stale_budget),
            false,
            None,
        ));
    }
    line1 = line1.push(space::horizontal());
    line1 = line1.push(
        text(right_label)
            .font(if right_bold { MONO_BOLD } else { MONO })
            .size(caption_px)
            .color(color(right_col.alpha(right_col.a * dim_factor))),
    );

    // ---- Line 2: project · model (elide middle) ----
    let proj_display = match item {
        SessionDisplayItem::Group(g) => g.project_label.as_str(),
        SessionDisplayItem::Single(s) => {
            if s.project.is_empty() { "/" } else { s.project.as_str() }
        }
    };
    let model_display = if s.model.is_empty() { "model unknown" } else { s.model.as_str() };
    let line2_raw = format!("{proj_display} · {model_display}");
    let line2 = text(elide_middle(&line2_raw, content_w, subtitle_px))
        .font(MONO)
        .size(subtitle_px)
        .color(color(ctx.theme.foreground.alpha(dim_factor)));

    let mut col = column![line1, line2].spacing(xs).width(Length::Fill);

    match item {
        SessionDisplayItem::Group(g) => {
            col = push_group_members(col, ui, g, flow.dense, content_w, tone, ctx);
        }
        SessionDisplayItem::Single(s) => {
            // ---- Line 3: topic / window title synopsis (2 lines normal, 1 dense) ----
            let topic_shown = display_topic(&s.topic, ctx.privacy);
            let (topic_text, topic_col, topic_bold) = if !topic_shown.is_empty() {
                (format!("↳ {topic_shown}"), tone, true)
            } else {
                let win_t = s
                    .window
                    .as_ref()
                    .map(|w| display_title(&w.title, ctx.privacy))
                    .unwrap_or_default();
                let fallback = if win_t.is_empty() { "topic unavailable".to_owned() } else { win_t };
                (format!("↳ {fallback}"), ctx.theme.text_dim(), false)
            };
            let max_lines = if flow.dense { 1 } else { 2 };
            let wrapped = wrap_elide_lines(&topic_text, content_w, body_small_px, max_lines);
            col = col.push(
                text(wrapped)
                    .font(if topic_bold { MONO_BOLD } else { MONO })
                    .size(body_small_px)
                    .color(color(topic_col.alpha(topic_col.a * dim_factor))),
            );

            // ---- Normal-only detail lines (hidden in dense mode) ----
            if !flow.dense {
                if !s.cwd.is_empty() {
                    let cwd = elide_middle(&display_path(&s.cwd, ctx.privacy), content_w, caption_px);
                    col = col.push(
                        text(cwd)
                            .font(MONO)
                            .size(caption_px)
                            .color(color(ctx.theme.text_faint().alpha(ctx.theme.text_faint().a * dim_factor))),
                    );
                }
                if !s.hosts.is_empty() {
                    let suffix = if s.window.is_some() {
                        " · click jumps to the pane"
                    } else if s.hosts.iter().any(|h| h.kind == HostKind::Background && h.attach_id.is_some()) {
                        " · click attaches a terminal"
                    } else {
                        " · no client window found"
                    };
                    let host_line = format!("hosted in {}{suffix}", session_host_label(s));
                    col = col.push(
                        text(elide_right(&host_line, content_w, caption_px))
                            .font(MONO)
                            .size(caption_px)
                            .color(color(tone.alpha(dim_factor))),
                    );
                }
                if !topic_shown.is_empty()
                    && let Some(w) = &s.window
                    && !w.title.is_empty()
                {
                    let wt = elide_right(&display_title(&w.title, ctx.privacy), content_w, caption_px);
                    col = col.push(
                        text(wt)
                            .font(MONO)
                            .size(caption_px)
                            .color(color(ctx.theme.text_dim().alpha(ctx.theme.text_dim().a * dim_factor))),
                    );
                }
                if let Some(g) = &s.git {
                    let mut parts = vec![
                        format!("git {}", g.branch),
                        if g.dirty > 0 { format!("{} changed", g.dirty) } else { "clean".into() },
                    ];
                    if g.ahead > 0 {
                        parts.push(format!("↑{}", g.ahead));
                    }
                    if g.behind > 0 {
                        parts.push(format!("↓{}", g.behind));
                    }
                    if g.conflicts > 0 {
                        parts.push(format!("{} conflicts", g.conflicts));
                    }
                    let git_col = if g.conflicts > 0 {
                        ctx.theme.red
                    } else if g.dirty > 0 {
                        ctx.theme.yellow
                    } else {
                        ctx.theme.green
                    };
                    col = col.push(
                        text(elide_right(&parts.join(" · "), content_w, caption_px))
                            .font(MONO)
                            .size(caption_px)
                            .color(color(git_col.alpha(dim_factor))),
                    );
                }
            }
        }
    }

    // ---- Last line (always): pid · name · ws · cpu · ram · proc · gpu ----
    let footer = elide_right(&resource_footer_line(s), content_w, caption_px);
    col = col.push(
        text(footer)
            .font(MONO)
            .size(caption_px)
            .color(color(ctx.theme.text_faint().alpha(ctx.theme.text_faint().a * dim_factor))),
    );

    let inner_content = container(col).padding(card_pad).width(Length::Fill);

    // Optional hover preview background image at opacity 0.28
    let preview_addr = s.window.as_ref().map(|w| w.address.as_str()).unwrap_or("");
    let layered: Element<'a, Msg> = if is_hovered
        && let Some(path) = preview.active_path(preview_addr, ctx.privacy)
    {
        let bg_img = image(image::Handle::from_path(path))
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Cover)
            .opacity(0.28_f32);
        Stack::new().push(inner_content).push_under(bg_img).into()
    } else {
        inner_content.into()
    };

    let bg = color(tone.alpha((if is_hovered { 0.16 } else { 0.08 }) * dim_factor));
    let border_col = if is_selected {
        color(tone)
    } else {
        color(tone.alpha((if is_hovered { 0.9 } else { 0.45 }) * dim_factor))
    };
    let border_w = if is_selected { 2.0 } else { 1.0 };
    let radius = ctx.theme.radius;

    let box_el = container(layered)
        .width(Length::Fixed(flow.card_width))
        .clip(true)
        .style(move |_t| container::Style {
            background: Some(bg.into()),
            border: Border { color: border_col, width: border_w, radius: radius.into() },
            ..Default::default()
        });

    let addr_opt = s.window.as_ref().filter(|w| !w.address.is_empty()).map(|w| w.address.clone());
    let mut area = mouse_area(box_el)
        .on_press(Msg::FocusMember {
            pid: s.pid,
            provider: s.provider.clone(),
            session: s.session.clone(),
        })
        .on_right_press(Msg::InspectMember {
            pid: s.pid,
            provider: s.provider.clone(),
            session: s.session.clone(),
        })
        .on_enter(Msg::HoverCard { key: Some(key), pid: Some(s.pid), address: addr_opt })
        .on_exit(Msg::HoverCard { key: None, pid: None, address: None });
    if is_session_focusable(s) {
        area = area.interaction(mouse::Interaction::Pointer);
    }
    area.into()
}

fn push_group_members<'a>(
    mut col: iced::widget::Column<'a, Msg>,
    ui: &'a SessionsUi,
    g: &SessionGroup<'a>,
    dense: bool,
    content_w: f32,
    tone: infomarchy_core::theme::Rgba,
    ctx: ViewCtx<'a>,
) -> iced::widget::Column<'a, Msg> {
    let caption_px = ctx.px(font::CAPTION);
    let xs = ctx.sp(spacing::XS);
    let radius = ctx.theme.radius;
    let limit = member_limit(dense, g.members.len());

    for m in g.members.iter().take(limit) {
        let at = session_activity_at(m);
        let name = if !m.project.is_empty() {
            m.project.as_str()
        } else if !m.name.is_empty() {
            m.name.as_str()
        } else {
            "session"
        };
        let label = if at > 0 {
            let idle_sec = ((ctx.now_ms - at).max(0) as f64) / 1000.0;
            format!("· {name}  {}", format_dur(idle_sec))
        } else {
            format!("· {name}")
        };
        let m_hovered = ui
            .hovered_member
            .as_ref()
            .is_some_and(|(p, s)| *p == m.pid && s == &m.session);
        let bg = if m_hovered { Some(color(tone.alpha(0.18)).into()) } else { None };
        let row_box = container(
            text(elide_right(&label, (content_w - 2.0 * xs).max(20.0), caption_px))
                .font(MONO)
                .size(caption_px)
                .color(color(ctx.theme.text_dim())),
        )
        .padding([xs * 0.5, xs])
        .width(Length::Fill)
        .style(move |_t| container::Style {
            background: bg,
            border: Border { radius: radius.into(), ..Default::default() },
            ..Default::default()
        });
        let row_area = mouse_area(row_box)
            .on_press(Msg::FocusMember {
                pid: m.pid,
                provider: m.provider.clone(),
                session: m.session.clone(),
            })
            .on_right_press(Msg::InspectMember {
                pid: m.pid,
                provider: m.provider.clone(),
                session: m.session.clone(),
            })
            .on_enter(Msg::HoverMember(Some((m.pid, m.session.clone()))))
            .on_exit(Msg::HoverMember(None))
            .interaction(mouse::Interaction::Pointer);
        col = col.push(row_area);
    }

    if g.members.len() > limit {
        let more = format!("+ {} more", g.members.len() - limit);
        col = col.push(
            text(elide_right(&more, content_w, caption_px))
                .font(MONO)
                .size(caption_px)
                .color(color(ctx.theme.text_faint())),
        );
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::session::{SessionResources, WindowRef};

    #[test]
    fn dense_flow_keeps_up_to_32_sessions_within_four_rows() {
        // Measured on Nathan's desk (info-ui.test.ts): left col 1327, pad 13, gap 11, fs 1.3333
        for n in [9usize, 12, 20, 25, 32] {
            let f = compute_flow(n, 1301.0, 11.0, 1.3333);
            assert!(f.dense);
            let rows = n.div_ceil(f.actual_columns);
            assert!(rows <= 4, "{n} sessions produced {rows} rows (cols={})", f.actual_columns);
        }
        let normal = compute_flow(4, 1301.0, 8.0, 1.0);
        assert!(!normal.dense);
        assert_eq!(normal.target_columns, 4);
    }

    #[test]
    fn hint_reports_real_total_under_project_filter_and_empty_state_matches_reason() {
        let now = 1_700_000_000_000i64;
        let hour = 3_600_000i64;
        let sessions = vec![
            AiSession {
                provider: "claude".into(),
                pid: 1,
                project: "atlas".into(),
                repo_root: "~/Code/atlas".into(),
                topic_at: now - 10_000,
                ..Default::default()
            },
            AiSession {
                provider: "codex".into(),
                pid: 2,
                project: "orbit".into(),
                repo_root: "~/Code/orbit".into(),
                topic_at: now - 10_000,
                ..Default::default()
            },
            AiSession {
                provider: "grok-bot".into(),
                pid: 3,
                project: "news".into(),
                repo_root: "~/Code/atlas".into(),
                topic_at: now - 5 * hour,
                ..Default::default()
            },
            AiSession {
                provider: "grok-bot".into(),
                pid: 3,
                project: "recipes".into(),
                repo_root: "~/Code/atlas".into(),
                topic_at: now - 5 * hour,
                ..Default::default()
            },
        ];
        let settings = DashboardSettings::default();
        let filtered_view = build_session_list(&sessions, &settings, Some("~/Code/atlas"), now);
        let hint = sessions_hint(sessions.len(), &filtered_view, &settings, Some("~/Code/atlas"));
        assert!(hint.contains("3 of 4 running · filtered by atlas"), "{hint}");
        assert!(hint.contains("2 quiet grouped"), "{hint}");
        assert!(hint.contains("▴▾ next to an agent name groups it"), "{hint}");

        let empty_filtered = build_session_list(&sessions, &settings, Some("~/Code/missing"), now);
        let empty = empty_state_text(sessions.len(), &empty_filtered, &settings, Some("~/Code/missing"), true);
        assert!(empty.contains("no sessions in missing — 4 running elsewhere"), "{empty}");
        assert!(!empty.contains("go start something"));
    }

    #[test]
    fn resource_footer_shows_em_dash_when_unavailable() {
        let bare = AiSession { pid: 99, ..Default::default() };
        assert_eq!(resource_footer_line(&bare), "pid 99 · no window · cpu — · ram — · — proc");

        let full = AiSession {
            pid: 42,
            name: "claude".into(),
            window: Some(WindowRef { address: "0x1".into(), title: String::new(), class: String::new(), workspace: 2 }),
            resources: Some(SessionResources {
                cpu_pct: 18.4,
                rss: 912_261_120,
                processes: 7,
                gpu_memory: Some(1_288_490_188),
            }),
            ..Default::default()
        };
        assert_eq!(
            resource_footer_line(&full),
            "pid 42 · claude · ws 2 · cpu 18.4% · ram 870M · 7 proc · gpu 1.2G"
        );
    }

    #[test]
    fn two_line_topic_wrap_elides_cleanly() {
        let out = wrap_elide_lines("Hardening atomic state persistence across restarts", 120.0, 11.0, 2);
        assert!(out.contains('\n'), "{out}");
        assert!(out.ends_with('…'), "{out}");
        let one = wrap_elide_lines("Hardening atomic state persistence", 120.0, 11.0, 1);
        assert!(!one.contains('\n'));
        assert!(one.ends_with('…'));
    }

    #[test]
    fn session_update_handles_group_toggle_hover_inspect_and_background_attach() {
        use std::time::Instant;
        use infomarchy_core::session::SessionHost;
        use infomarchy_core::{ActionRequest, OmarchyTheme, Snapshot};

        let mut snap = Snapshot::default();
        snap.ai.sessions.push(AiSession {
            provider: "claude".into(),
            pid: 88,
            started_at: 100,
            session: "sess_12345678".into(),
            hosts: vec![SessionHost {
                kind: HostKind::Background,
                attach_id: Some("att_12345678".into()),
                ..Default::default()
            }],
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
            now_ms: 5000,
            anim: Instant::now(),
            width: 1200.0,
            project_filter: None,
            selected_pid: None,
        };
        let mut ui = SessionsUi::default();
        let mut inspector = InspectorUi::default();
        let mut preview = PreviewUi::default();

        // Toggle group for grok-bot (default collapsed=true -> false)
        assert_eq!(
            update(&mut ui, &mut inspector, &mut preview, Msg::ToggleGroup { provider: "grok-bot".into() }, &ctx),
            Effect::Settings(SettingsChange::SessionGroupCollapsed { id: "grok-bot".into(), collapsed: false })
        );
        // Invalid provider key is ignored
        assert_eq!(
            update(&mut ui, &mut inspector, &mut preview, Msg::ToggleGroup { provider: "../bad".into() }, &ctx),
            Effect::None
        );
        // Focusing a background Claude session with no window emits AttachSession
        assert_eq!(
            update(&mut ui, &mut inspector, &mut preview, Msg::Focus { pid: 88 }, &ctx),
            Effect::Action(ActionRequest::AttachSession { attach_id: "att_12345678".into() })
        );
        // Inspect opens inspector for that session
        update(&mut ui, &mut inspector, &mut preview, Msg::Inspect { pid: 88 }, &ctx);
        assert_eq!(inspector.open, Some(88));
        // Hover forwards window address to preview
        update(
            &mut ui,
            &mut inspector,
            &mut preview,
            Msg::HoverCard { key: Some("k".into()), pid: Some(88), address: Some("0xbeef".into()) },
            &ctx,
        );
        assert_eq!(preview.address.as_deref(), Some("0xbeef"));
    }
}
