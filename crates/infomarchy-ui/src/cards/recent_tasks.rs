//! RECENT TASKS · WHAT GOT ASKED (UI_SPEC §5.6, `InfoView.qml:2306-2470`, `3530-3567`):
//! - Filterable by clicked Activity heatmap hour + provider + project filter + search.
//! - Fair 80-row (or 200-row when searching/filtered) window preserving pinned-first
//!   and newest-first order while reserving ≤6 rows per provider.
//! - Redacted prompts masked to first 4 words + `" ···"` in Privacy mode.
//! - Left click focuses live window or resumes resumable session; right click opens
//!   the centered Prompt Actions drawer (copy excerpt, pin/unpin, open project,
//!   same-session recent prompts).

use std::collections::HashSet;

use iced::widget::{column, container, mouse_area, row, scrollable, space, text, text_input};
use iced::{mouse, Alignment, Border, Color, Element, Length, Shadow};
use infomarchy_core::recent::RecentTask;
use infomarchy_core::theme::{font, spacing};
use infomarchy_core::ActionRequest;

use super::{
    action_tag, basename, can_open_project, can_resume, display_prompt, estimate_tag_width,
    format_ago, project_matches_key, provider_label, wrap_flow,
};
use crate::common::{color, Effect, SettingsChange, ViewCtx};
use crate::widgets::elide::{elide_left, elide_right};
use crate::widgets::{card, MONO, MONO_BOLD};

#[derive(Debug, Default, Clone)]
pub struct RecentUi {
    pub search: String,
    /// Open prompt drawer: `pin_key()` of the selected row.
    pub drawer: Option<String>,
    /// Currently hovered row (`pin_key()`).
    pub hovered: Option<String>,
    /// Activity heatmap hour cell filter (`0..168`), synced from `charts.activity`.
    pub activity_cell: Option<usize>,
    /// Activity heatmap provider filter, synced from `charts.activity`.
    pub activity_provider: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Search(String),
    ClearSearch,
    OpenDrawer(String),
    CloseDrawer,
    Pin { key: String, pinned: bool },
    Hover(Option<String>),
    ActivateRow(String),
    CopyExcerpt(String),
    OpenProject(String),
    SetActivityFilter { cell: Option<usize>, provider: Option<String> },
    ClearActivityFilter,
    SwallowClick,
}

pub fn update(ui: &mut RecentUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::SwallowClick => Effect::None,
        Msg::Search(s) => {
            ui.search = s;
            Effect::None
        }
        Msg::ClearSearch => {
            ui.search.clear();
            Effect::None
        }
        Msg::OpenDrawer(k) => {
            ui.drawer = Some(k);
            Effect::None
        }
        Msg::CloseDrawer => {
            ui.drawer = None;
            Effect::None
        }
        Msg::Hover(k) => {
            ui.hovered = k;
            Effect::None
        }
        Msg::Pin { key, pinned } => Effect::Settings(SettingsChange::PinPrompt { key, pinned }),
        Msg::CopyExcerpt(text) => {
            if text.is_empty() {
                Effect::None
            } else {
                Effect::Action(ActionRequest::CopyText { text })
            }
        }
        Msg::OpenProject(path) => {
            if !can_open_project(&path) {
                return Effect::None;
            }
            Effect::Action(ActionRequest::OpenPath { path })
        }
        Msg::SetActivityFilter { cell, provider } => {
            ui.activity_cell = cell;
            ui.activity_provider = provider;
            Effect::None
        }
        Msg::ClearActivityFilter => {
            ui.activity_cell = None;
            ui.activity_provider = None;
            Effect::None
        }
        Msg::ActivateRow(key) => {
            let Some(r) = ctx.snapshot.ai.recent.iter().find(|r| r.pin_key() == key) else {
                return Effect::None;
            };
            if r.live
                && let Some(w) = &r.window
                && !w.address.is_empty()
            {
                return Effect::batch([
                    Effect::Action(ActionRequest::FocusWindow { address: w.address.clone() }),
                    Effect::CloseOverlay,
                ]);
            }
            if !r.live && can_resume(&r.provider, &r.session) {
                return Effect::batch([
                    Effect::Action(ActionRequest::ResumeSession {
                        provider: r.provider.clone(),
                        session: r.session.clone(),
                        cwd: r.project.clone(),
                    }),
                    Effect::CloseOverlay,
                ]);
            }
            Effect::None
        }
    }
}

// ---------------------------------------------------------------------------
// Filtering & fair window (exact InfoView.qml parity, unit-tested)
// ---------------------------------------------------------------------------

fn fair_key(r: &RecentTask) -> String {
    let prefix: String = r.text.chars().take(80).collect();
    format!("{}\0{}\0{}\0{prefix}", r.provider, r.ts, r.session)
}

/// `InfoView.fairRecentWindow(rows, limit, reserved)`:
/// Reserve up to `reserved` rows per provider so quiet providers survive a busy
/// week, then fill up to `limit`, preserving the caller's pinned-first /
/// newest-first order and deduplicating keys.
pub fn fair_recent_window<'a>(
    rows: &[&'a RecentTask],
    limit: usize,
    reserved: usize,
) -> Vec<&'a RecentTask> {
    if rows.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut providers: Vec<&str> = Vec::new();
    for r in rows {
        if !r.provider.is_empty() && !providers.iter().any(|p| *p == r.provider) {
            providers.push(r.provider.as_str());
        }
    }
    let per = (limit / providers.len().max(1)).min(reserved.max(1)).max(1);

    let mut included: HashSet<String> = HashSet::new();
    let mut count = 0usize;
    for prov in providers {
        let mut taken = 0usize;
        for r in rows {
            if taken >= per || count >= limit {
                break;
            }
            if r.provider != prov {
                continue;
            }
            let k = fair_key(r);
            if included.insert(k) {
                taken += 1;
                count += 1;
            }
        }
    }
    for r in rows {
        if count >= limit {
            break;
        }
        let k = fair_key(r);
        if included.insert(k) {
            count += 1;
        }
    }

    // Preserve caller order and emit each key at most once.
    let mut out = Vec::with_capacity(count);
    for &r in rows {
        let k = fair_key(r);
        if included.remove(&k) {
            out.push(r);
        }
    }
    out
}

pub fn is_activity_filter_active(ui: &RecentUi, ctx: &ViewCtx<'_>) -> bool {
    ctx.settings.section_enabled("activity")
        && (ui.activity_cell.is_some()
            || ui.activity_provider.as_deref().is_some_and(|p| !p.is_empty()))
}

pub fn filter_recent<'a>(ui: &RecentUi, ctx: &ViewCtx<'a>) -> Vec<&'a RecentTask> {
    let activity_active = is_activity_filter_active(ui, ctx);
    let query = ui.search.trim().to_ascii_lowercase();
    let mut chosen: Vec<&'a RecentTask> = ctx
        .snapshot
        .ai
        .recent
        .iter()
        .filter(|r| project_matches_key(&r.project, ctx.project_filter))
        .filter(|r| {
            if !activity_active {
                return true;
            }
            let cell_ok = ui.activity_cell.is_none_or(|c| r.activity_cell == c as i32);
            let prov_ok = ui
                .activity_provider
                .as_deref()
                .filter(|p| !p.is_empty())
                .is_none_or(|p| r.provider.eq_ignore_ascii_case(p));
            cell_ok && prov_ok
        })
        .filter(|r| {
            if query.is_empty() {
                return true;
            }
            let hay = format!("{} {} {}", r.text, r.project, r.provider).to_ascii_lowercase();
            hay.contains(&query)
        })
        .collect();

    let limit = if !query.is_empty() || activity_active { 200 } else { 80 };
    // Sort BEFORE slicing so old pinned prompts stay at the top.
    chosen.sort_by(|a, b| {
        let pa = ctx.settings.pinned_prompts.get(&a.pin_key()).copied().unwrap_or(false);
        let pb = ctx.settings.pinned_prompts.get(&b.pin_key()).copied().unwrap_or(false);
        pb.cmp(&pa).then_with(|| b.ts.cmp(&a.ts))
    });
    fair_recent_window(&chosen, limit, 6)
}

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

pub fn view<'a>(ui: &'a RecentUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let rows = filter_recent(ui, &ctx);
    let activity_active = is_activity_filter_active(ui, &ctx);
    let searching = !ui.search.trim().is_empty();

    let hint = if searching {
        format!("{} matches", rows.len())
    } else if activity_active {
        format!("filtered · {} shown", rows.len())
    } else {
        "80 loaded · wheel anywhere · drag scrollbar".into()
    };

    let fs = ctx.theme.font_scale;
    let pad = ctx.sp(spacing::XL);
    let sm = ctx.sp(spacing::SM);
    let md = ctx.sp(spacing::MD);
    let xs = ctx.sp(spacing::XS);
    let inner_w = (ctx.width - 2.0 * pad - 2.0).max(200.0);
    let scroll_w = (14.0 * fs).round().max(12.0);
    let row_w = (inner_w - scroll_w - xs).max(160.0);

    let caption_px = ctx.px(font::CAPTION);
    let body_small_px = ctx.px(font::BODY_SMALL);
    let body_px = ctx.px(font::BODY);
    let radius = ctx.theme.radius;

    // ---- Search box (28*fs, ⌕ glyph, disabled on desk) ----
    let search_h = (28.0 * fs).round();
    let placeholder = if ctx.keyboard_available {
        "search prompt, project, or provider…"
    } else {
        "search in the overlay · SUPER+D"
    };
    let fg = color(ctx.theme.foreground);
    let faint = color(ctx.theme.text_faint());
    let cyan = color(ctx.theme.cyan);
    let sel_bg = color(ctx.theme.cyan.alpha(0.45));
    let mut input = text_input(placeholder, &ui.search)
        .font(MONO)
        .size(body_small_px)
        .padding([xs, sm])
        .width(Length::Fill)
        .style(move |_t, status| {
            let (bg_a, b_col) = match status {
                text_input::Status::Focused { .. } => (0.10, Color { a: 0.65, ..cyan }),
                _ => (0.045, Color { a: 0.14, ..fg }),
            };
            text_input::Style {
                background: Color { a: bg_a, ..fg }.into(),
                border: Border { color: b_col, width: 1.0, radius: radius.into() },
                icon: faint,
                placeholder: faint,
                value: fg,
                selection: sel_bg,
            }
        });
    if ctx.keyboard_available {
        input = input.on_input(Msg::Search);
    }

    let mut search_bar = row![
        text("⌕").font(MONO).size(body_px).color(faint),
        input,
    ]
    .spacing(sm)
    .align_y(Alignment::Center)
    .height(Length::Fixed(search_h));
    if !ui.search.is_empty() {
        search_bar = search_bar.push(
            mouse_area(text("×").font(MONO).size(body_px).color(color(ctx.theme.text_dim())))
                .on_press(Msg::ClearSearch)
                .interaction(mouse::Interaction::Pointer),
        );
    }
    let search_box = container(search_bar).width(Length::Fill);

    // ---- List / empty state ----
    let list_el: Element<'a, Msg> = if rows.is_empty() {
        let empty = if activity_active || searching {
            "no prompts in this filter"
        } else {
            "no recent prompts"
        };
        container(text(empty).font(MONO).size(body_small_px).color(faint))
            .padding(md)
            .width(Length::Fill)
            .into()
    } else {
        let ago_w = (28.0 * fs).round();
        let proj_w = (110.0 * fs).round();
        let mut items = column![].spacing(xs).width(Length::Fill);

        for r in &rows {
            let key = r.pin_key();
            let pinned = ctx.settings.pinned_prompts.get(&key).copied().unwrap_or(false);
            let tone = ctx.theme.provider_color(&r.provider);
            let live = r.live;
            let navigable = live && r.window.as_ref().is_some_and(|w| !w.address.is_empty());
            let resumable = !live && can_resume(&r.provider, &r.session);
            let hovered = ui.hovered.as_deref() == Some(key.as_str());
            let alpha = if live { 1.0 } else if resumable { 0.62 } else { 0.40 };

            let ago_str = format!(
                "{}{}",
                if pinned { "★" } else { "" },
                format_ago(r.ts, ctx.now_ms)
            );
            let ago_col = if pinned { tone } else { ctx.theme.text_faint() };
            let prov_lbl = provider_label(&r.provider);
            let prov_w = estimate_tag_width(ctx.theme, &prov_lbl);
            let proj_shown = elide_left(basename(&r.project), proj_w, caption_px);
            let hover_badge_w = if hovered && (navigable || resumable) { 46.0 * fs } else { 0.0 };
            let prompt_w = (row_w - ago_w - prov_w - proj_w - hover_badge_w - 4.0 * md - 2.0 * sm).max(40.0);
            let prompt_shown = elide_right(&display_prompt(&r.text, ctx.privacy), prompt_w, body_small_px);

            let mut rrow = row![
                container(
                    text(ago_str)
                        .font(MONO)
                        .size(caption_px)
                        .color(color(ago_col.alpha(ago_col.a * alpha)))
                        .align_x(iced::alignment::Horizontal::Right),
                )
                .width(Length::Fixed(ago_w))
                .align_x(Alignment::End),
                action_tag(ctx.theme, &prov_lbl, tone, alpha, None, false, None),
                container(
                    text(proj_shown)
                        .font(MONO)
                        .size(caption_px)
                        .color(color(ctx.theme.text_dim().alpha(ctx.theme.text_dim().a * alpha))),
                )
                .width(Length::Fixed(proj_w)),
                text(prompt_shown)
                    .font(MONO)
                    .size(body_small_px)
                    .color(color(ctx.theme.foreground.alpha(alpha)))
                    .width(Length::Fill),
            ]
            .spacing(md)
            .align_y(Alignment::Center);

            if hovered && (navigable || resumable) {
                rrow = rrow.push(
                    text(if navigable { "FOCUS" } else { "RESUME" })
                        .font(MONO_BOLD)
                        .size(caption_px)
                        .color(color(tone)),
                );
            }

            let bg = if live || resumable {
                let a = if hovered { 0.16 } else if live { 0.07 } else { 0.025 };
                Some(color(tone.alpha(a)).into())
            } else {
                None
            };
            let (b_col, b_w) = if live || (resumable && hovered) {
                (color(tone.alpha(if hovered { 0.65 } else { 0.22 })), 1.0)
            } else {
                (Color::TRANSPARENT, 0.0)
            };

            let row_box = container(rrow)
                .padding([xs, sm])
                .width(Length::Fill)
                .style(move |_t| container::Style {
                    background: bg,
                    border: Border { color: b_col, width: b_w, radius: radius.into() },
                    ..Default::default()
                });

            let mut area = mouse_area(row_box)
                .on_press(Msg::ActivateRow(key.clone()))
                .on_right_press(Msg::OpenDrawer(key.clone()))
                .on_enter(Msg::Hover(Some(key)))
                .on_exit(Msg::Hover(None));
            if navigable || resumable {
                area = area.interaction(mouse::Interaction::Pointer);
            }
            items = items.push(area);
        }

        let scroller_w = (8.0 * fs).round().max(6.0);
        let rail_bg_hover = Color { a: 0.09, ..fg };
        let thumb_col = cyan;
        scrollable(items)
            .height(Length::Fixed((260.0 * fs).round()))
            .direction(scrollable::Direction::Vertical(
                scrollable::Scrollbar::new().width(scroll_w).scroller_width(scroller_w),
            ))
            .style(move |_t, status| {
                let (rail_bg, thumb_a) = match status {
                    scrollable::Status::Dragged { is_vertical_scrollbar_dragged: true, .. } => {
                        (Some(rail_bg_hover.into()), 1.0)
                    }
                    scrollable::Status::Hovered { is_vertical_scrollbar_hovered: true, .. } => {
                        (Some(rail_bg_hover.into()), 0.78)
                    }
                    _ => (None, 0.55),
                };
                let rail = scrollable::Rail {
                    background: rail_bg,
                    border: Border { radius: (scroll_w / 2.0).into(), ..Default::default() },
                    scroller: scrollable::Scroller {
                        background: Color { a: thumb_a, ..thumb_col }.into(),
                        border: Border { radius: (scroller_w / 2.0).into(), ..Default::default() },
                    },
                };
                scrollable::Style {
                    container: container::Style::default(),
                    vertical_rail: rail,
                    horizontal_rail: rail,
                    gap: None,
                    auto_scroll: scrollable::AutoScroll {
                        background: Color::TRANSPARENT.into(),
                        border: Border::default(),
                        shadow: Shadow::default(),
                        icon: Color::TRANSPARENT,
                    },
                }
            })
            .into()
    };

    card(
        ctx.theme,
        "RECENT TASKS · WHAT GOT ASKED",
        &hint,
        column![search_box, list_el].spacing(sm).width(Length::Fill).into(),
    )
}

/// Centered Prompt Actions drawer (right-click a recent row, UI_SPEC §5.6).
pub fn view_drawer<'a>(ui: &'a RecentUi, ctx: ViewCtx<'a>) -> Option<Element<'a, Msg>> {
    let key = ui.drawer.as_ref()?;
    let r = ctx.snapshot.ai.recent.iter().find(|r| &r.pin_key() == key)?;
    let fs = ctx.theme.font_scale;
    let gap = ctx.sp(spacing::LG);
    let pad = ctx.sp(spacing::XL);
    let md = ctx.sp(spacing::MD);
    let sm = ctx.sp(spacing::SM);

    let max_w = (720.0 * fs).round();
    let modal_w = if ctx.width > 0.0 { (ctx.width - 4.0 * gap).min(max_w).max(280.0) } else { max_w };
    let inner_w = (modal_w - 2.0 * pad - 2.0).max(200.0);

    let tone = ctx.theme.provider_color(&r.provider);
    let caption_px = ctx.px(font::CAPTION);
    let body_small_px = ctx.px(font::BODY_SMALL);
    let body_px = ctx.px(font::BODY);
    let subtitle_px = ctx.px(font::SUBTITLE);

    let header = row![
        text(format!("{} PROMPT ACTIONS", provider_label(&r.provider)))
            .font(MONO_BOLD)
            .size(subtitle_px)
            .color(color(tone)),
        space::horizontal(),
        action_tag(ctx.theme, "CLOSE", ctx.theme.text_dim(), 1.0, None, false, Some(Msg::CloseDrawer)),
    ]
    .spacing(md)
    .align_y(Alignment::Center);

    let pinned = ctx.settings.pinned_prompts.get(key).copied().unwrap_or(false);
    let pin_lbl = if pinned { "UNPIN" } else { "PIN" };
    let mut actions: Vec<(f32, Element<'a, Msg>)> = vec![
        (
            estimate_tag_width(ctx.theme, "COPY EXCERPT"),
            action_tag(
                ctx.theme,
                "COPY EXCERPT",
                ctx.theme.cyan,
                1.0,
                None,
                false,
                Some(Msg::CopyExcerpt(r.text.clone())),
            ),
        ),
        (
            estimate_tag_width(ctx.theme, pin_lbl),
            action_tag(
                ctx.theme,
                pin_lbl,
                ctx.theme.yellow,
                1.0,
                None,
                false,
                Some(Msg::Pin { key: key.clone(), pinned: !pinned }),
            ),
        ),
    ];
    if can_open_project(&r.project) {
        actions.push((
            estimate_tag_width(ctx.theme, "OPEN PROJECT"),
            action_tag(
                ctx.theme,
                "OPEN PROJECT",
                ctx.theme.green,
                1.0,
                None,
                false,
                Some(Msg::OpenProject(r.project.clone())),
            ),
        ));
    }

    let mut body = column![
        header,
        text(display_prompt(&r.text, ctx.privacy))
            .font(MONO)
            .size(body_px)
            .color(color(ctx.theme.foreground)),
        wrap_flow(actions, inner_w, sm, sm),
    ]
    .spacing(md)
    .width(Length::Fill);

    let same_session: Vec<&RecentTask> = if r.session.is_empty() {
        Vec::new()
    } else {
        ctx.snapshot
            .ai
            .recent
            .iter()
            .filter(|item| item.provider == r.provider && item.session == r.session)
            .take(5)
            .collect()
    };
    if same_session.len() > 1 {
        body = body.push(
            text(format!("SAME SESSION · {} RECENT PROMPTS", same_session.len()))
                .font(MONO_BOLD)
                .size(caption_px)
                .color(color(ctx.theme.text_faint())),
        );
        for item in same_session {
            let bullet = format!("• {}", display_prompt(&item.text, ctx.privacy));
            body = body.push(
                text(elide_right(&bullet, inner_w, body_small_px))
                    .font(MONO)
                    .size(body_small_px)
                    .color(color(ctx.theme.text_dim())),
            );
        }
    }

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
    use infomarchy_core::{DashboardSettings, OmarchyTheme, Snapshot};

    fn task(provider: &str, ts: i64, session: &str, text: &str, cell: i32, project: &str) -> RecentTask {
        RecentTask {
            provider: provider.into(),
            ts,
            session: session.into(),
            text: text.into(),
            activity_cell: cell,
            project: project.into(),
            ..Default::default()
        }
    }

    #[test]
    fn fair_recent_window_keeps_quieter_providers_and_pinned_order() {
        let mut rows = Vec::new();
        for i in 0..90 {
            rows.push(task("claude", 1000 - i, &format!("c{i}"), &format!("c{i}"), 1, "~/Code/a"));
        }
        rows.push(task("opencode", 10, "o1", "oc", 1, "~/Code/a"));
        rows.push(task("pi", 9, "p1", "pi", 1, "~/Code/a"));
        let refs: Vec<&RecentTask> = rows.iter().collect();
        let out = fair_recent_window(&refs, 80, 6);
        assert_eq!(out.len(), 80);
        assert!(out.iter().any(|r| r.provider == "opencode"));
        assert!(out.iter().any(|r| r.provider == "pi"));
        // Preserves descending timestamp order
        assert!(out.windows(2).all(|w| w[0].ts >= w[1].ts));
    }

    #[test]
    fn filter_recent_combines_activity_cell_provider_project_search_and_pins() {
        let mut snap = Snapshot::default();
        snap.ai.recent = vec![
            task("claude", 100, "s1", "old pinned task", 12, "~/Code/atlas"),
            task("claude", 500, "s2", "newer atlas task", 12, "~/Code/atlas"),
            task("codex", 600, "s3", "codex atlas task", 12, "~/Code/atlas"),
            task("claude", 700, "s4", "other cell", 99, "~/Code/atlas"),
            task("claude", 800, "s5", "other project", 12, "~/Code/orbit"),
        ];
        let mut settings = DashboardSettings::default();
        settings.pinned_prompts.insert(snap.ai.recent[0].pin_key(), true);
        let theme = OmarchyTheme::default();
        let ui = RecentUi {
            activity_cell: Some(12),
            activity_provider: Some("claude".into()),
            ..Default::default()
        };
        let ctx = ViewCtx {
            snapshot: &snap,
            settings: &settings,
            theme: &theme,
            privacy: false,
            keyboard_available: true,
            now_ms: 1000,
            anim: Instant::now(),
            width: 1000.0,
            project_filter: Some("~/Code/atlas"),
            selected_pid: None,
        };
        let out = filter_recent(&ui, &ctx);
        assert_eq!(out.len(), 2);
        // Pinned old prompt sorts first!
        assert_eq!(out[0].text, "old pinned task");
        assert_eq!(out[1].text, "newer atlas task");
    }
}
