//! WHAT CHANGED + PROJECT HEALTH (UI_SPEC §5.4):
//! - **WHAT CHANGED**: top 3 repos sorted by unseen then `committedAt`, cyan
//!   breathing glow while unseen, click marks fingerprint seen (`seenChanges`)
//!   and toggles expand chevron (`▴`/`▾`), expanded file tags (click copies
//!   path), `OPEN PROJECT` tag, commit summary line. Keeps expanded row visible
//!   even after marking it seen re-sorts it.
//! - **PROJECT HEALTH**: top 4 repos, red glow when blocked, status tag
//!   (`BLOCKED` / `ACTIVE` / `BEHIND` / `CHANGED` / `NO REPO` / `HEALTHY`),
//!   branch/dirty/ahead/behind/conflicts/CI detail, `N AI`, clickable `[OPEN]`
//!   tag, and row click toggling the dashboard-wide project filter.

use iced::mouse;
use iced::widget::text::Wrapping;
use iced::widget::{column, container, mouse_area, row, space, text, Row};
use iced::{Alignment, Border, Element, Length};
use infomarchy_core::repo::RepoHealth;
use infomarchy_core::session::{CiState, RepoChanges};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::{ActionRequest, DashboardSettings, OmarchyTheme};

use crate::charts::{chip_tag, glow_card};
use crate::common::{color, Effect, SettingsChange, ViewCtx};
use crate::widgets::{elide_middle, elide_right, status_dot, MONO, MONO_BOLD};

#[derive(Debug, Default)]
pub struct RepoUi {
    /// Currently expanded row key in WHAT CHANGED.
    pub expanded_change: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    /// Toggle project filter on/off for `repo`.
    Filter(String),
    /// Mark a repo change fingerprint as seen (without expanding).
    MarkSeen { repo: String, fingerprint: String },
    /// Click on a WHAT CHANGED row: mark fingerprint seen + toggle expansion.
    ToggleChange { repo: String, fingerprint: String },
    /// Copy a changed file path to the clipboard.
    CopyPath(String),
    /// Open project directory in terminal / file manager.
    OpenProject(String),
}

pub fn update(ui: &mut RepoUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::Filter(repo) => {
            if ctx.project_filter == Some(repo.as_str()) {
                Effect::ProjectFilter(None)
            } else {
                Effect::ProjectFilter(Some(repo))
            }
        }
        Msg::MarkSeen { repo, fingerprint } => {
            if fingerprint.is_empty() {
                Effect::None
            } else {
                Effect::Settings(SettingsChange::MarkChangesSeen { repo, fingerprint })
            }
        }
        Msg::ToggleChange { repo, fingerprint } => {
            if ui.expanded_change.as_deref() == Some(repo.as_str()) {
                ui.expanded_change = None;
            } else {
                ui.expanded_change = Some(repo.clone());
            }
            if fingerprint.is_empty() {
                Effect::None
            } else {
                Effect::Settings(SettingsChange::MarkChangesSeen { repo, fingerprint })
            }
        }
        Msg::CopyPath(text) => Effect::Action(ActionRequest::CopyText { text }),
        Msg::OpenProject(path) => Effect::Action(ActionRequest::OpenPath { path }),
    }
}

/// Stable repo grouping key (`InfoView.projectKey`).
pub fn project_key(p: &RepoHealth) -> &str {
    for candidate in [&p.repo_root, &p.key, &p.cwd, &p.project] {
        if !candidate.is_empty() {
            return candidate.as_str();
        }
    }
    ""
}

pub fn project_matches_filter(p: &RepoHealth, filter: Option<&str>) -> bool {
    let Some(f) = filter.filter(|s| !s.is_empty()) else {
        return true;
    };
    let k = project_key(p);
    k == f || k.starts_with(&format!("{f}/"))
}

pub fn change_unseen(p: &RepoHealth, settings: &DashboardSettings) -> bool {
    let Some(c) = &p.changes else { return false };
    if c.fingerprint.is_empty() {
        return false;
    }
    let key = project_key(p);
    settings.seen_changes.get(key).map(String::as_str) != Some(c.fingerprint.as_str())
}

pub fn project_tone(theme: &OmarchyTheme, status: &str) -> Rgba {
    match status.to_ascii_lowercase().as_str() {
        "blocked" | "conflict" | "failing" => theme.red,
        "running" | "active" => theme.cyan,
        "behind" | "changed" => theme.yellow,
        "unknown" | "no-repo" => theme.text_faint(),
        _ => theme.green,
    }
}

pub fn project_status_label(status: &str) -> &'static str {
    match status.to_ascii_lowercase().as_str() {
        "blocked" | "conflict" | "failing" => "BLOCKED",
        "running" | "active" => "ACTIVE",
        "behind" => "BEHIND",
        "changed" => "CHANGED",
        "unknown" | "no-repo" => "NO REPO",
        _ => "HEALTHY",
    }
}

pub fn ci_label(ci: Option<&CiState>) -> String {
    let Some(ci) = ci else {
        return "CI —".to_owned();
    };
    let state = ci.state.trim();
    if state.is_empty() || state.eq_ignore_ascii_case("unavailable") {
        return "CI —".to_owned();
    }
    let formatted = state.replace('_', " ").to_ascii_uppercase();
    if ci.stale {
        format!("CI {formatted} · STALE")
    } else {
        format!("CI {formatted}")
    }
}

/// Summary text for WHAT CHANGED (`InfoView.changeSummary`).
pub fn change_summary(c: &RepoChanges) -> String {
    let mut parts = Vec::new();
    if c.count > 0 {
        parts.push(format!(
            "{} file{}",
            c.count,
            if c.count == 1 { "" } else { "s" }
        ));
    }
    if c.staged > 0 {
        parts.push(format!("{} staged", c.staged));
    }
    if c.untracked > 0 {
        parts.push(format!("{} new", c.untracked));
    }
    if c.test_files > 0 {
        parts.push(format!("{} test", c.test_files));
    }
    if c.additions > 0 || c.deletions > 0 {
        parts.push(format!("+{}/−{}", c.additions, c.deletions));
    }
    if parts.is_empty() {
        let head = if c.head_short.is_empty() {
            "HEAD"
        } else {
            c.head_short.as_str()
        };
        format!("clean at {head}")
    } else {
        parts.join(" · ")
    }
}

/// Select the top 3 change rows, keeping `expanded_key` visible if marking it
/// seen pushed it below index 2.
pub fn visible_change_rows<'a>(
    projects: &'a [RepoHealth],
    settings: &DashboardSettings,
    project_filter: Option<&str>,
    expanded_key: Option<&str>,
) -> Vec<&'a RepoHealth> {
    let mut list: Vec<&RepoHealth> = projects
        .iter()
        .filter(|p| p.changes.is_some() && project_matches_filter(p, project_filter))
        .collect();
    list.sort_by(|a, b| {
        change_unseen(b, settings)
            .cmp(&change_unseen(a, settings))
            .then_with(|| {
                let ca = a.changes.as_ref().map_or(0, |c| c.committed_at);
                let cb = b.changes.as_ref().map_or(0, |c| c.committed_at);
                cb.cmp(&ca)
            })
    });
    let mut shown: Vec<&RepoHealth> = list.iter().copied().take(3).collect();
    if let Some(exp) = expanded_key
        && !shown.iter().any(|p| project_key(p) == exp)
        && let Some(&item) = list.iter().find(|p| project_key(p) == exp)
    {
        if shown.len() >= 3 {
            shown.truncate(2);
        }
        shown.push(item);
    }
    shown
}

/// Backward-compatible stateless entry point (prefer [`view_changes_with`]).
pub fn view_changes<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    view_changes_with(None, ctx)
}

pub fn view_changes_with<'a>(expanded_key: Option<&str>, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let t = ctx.theme;
    let fs = t.font_scale;
    let cap_px = ctx.px(font::CAPTION);
    let body_sm_px = ctx.px(font::BODY_SMALL);
    let sp_xs = ctx.sp(spacing::XS);
    let sp_sm = ctx.sp(spacing::SM);
    // `layout.rs` already passes the per-card width in `ctx.width`!
    let inner_w = (ctx.width - ctx.sp(spacing::XL) * 2.0).max(80.0);
    let row_inner_w = (inner_w - sp_sm * 2.0).max(60.0);

    let filtered: Vec<&RepoHealth> = ctx
        .snapshot
        .ai
        .projects
        .iter()
        .filter(|p| p.changes.is_some() && project_matches_filter(p, ctx.project_filter))
        .collect();
    let unseen_count = filtered
        .iter()
        .filter(|p| change_unseen(p, ctx.settings))
        .count();
    let shown = visible_change_rows(
        &ctx.snapshot.ai.projects,
        ctx.settings,
        ctx.project_filter,
        expanded_key,
    );

    let mut rows = column![].spacing(sp_sm).width(Length::Fill);
    let name_w = (120.0 * fs).round().min((row_inner_w * 0.35).max(36.0));
    let sum_w = (row_inner_w - name_w - 7.0 - sp_sm * 3.0 - 16.0).max(0.0);

    for p in shown {
        let Some(c) = &p.changes else { continue };
        let key = project_key(p).to_owned();
        let unseen = change_unseen(p, ctx.settings);
        let expanded = expanded_key == Some(key.as_str());
        let tone = project_tone(t, &p.status);
        let title_str = if p.project.is_empty() { key.as_str() } else { p.project.as_str() };

        let dot_col = if unseen { tone } else { t.text_faint() };
        let sum_col = if unseen { tone } else { t.text_dim() };
        let name_font = if unseen { MONO_BOLD } else { MONO };

        let sum_slot: Element<'a, Msg> = if sum_w >= cap_px * 1.8 {
            container(
                text(elide_right(&change_summary(c), sum_w, cap_px))
                    .font(MONO)
                    .size(cap_px)
                    .color(color(sum_col))
                    .wrapping(Wrapping::None),
            )
            .width(Length::Fill)
            .clip(true)
            .into()
        } else {
            space::horizontal().into()
        };

        let header = mouse_area(
            row![
                status_dot(dot_col, 7.0),
                text(elide_middle(title_str, name_w, body_sm_px))
                    .font(name_font)
                    .size(body_sm_px)
                    .color(color(t.foreground))
                    .width(Length::Fixed(name_w))
                    .wrapping(Wrapping::None),
                sum_slot,
                text(if expanded { "▴" } else { "▾" })
                    .font(MONO)
                    .size(cap_px)
                    .color(color(t.text_faint()))
                    .wrapping(Wrapping::None),
            ]
            .spacing(sp_sm)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .on_press(Msg::ToggleChange {
            repo: key.clone(),
            fingerprint: c.fingerprint.clone(),
        })
        .interaction(mouse::Interaction::Pointer);

        let mut inner = column![header].spacing(sp_xs).width(Length::Fill);
        if expanded {
            let mut tags: Vec<Element<'a, Msg>> = c
                .files
                .iter()
                .map(|f| {
                    chip_tag(
                        t,
                        f,
                        tone,
                        1.0,
                        None,
                        Some(Msg::CopyPath(f.clone())),
                    )
                })
                .collect();
            if !p.cwd.is_empty() {
                tags.push(chip_tag(
                    t,
                    "OPEN PROJECT",
                    t.green,
                    1.0,
                    None,
                    Some(Msg::OpenProject(p.cwd.clone())),
                ));
            }
            if !tags.is_empty() {
                inner = inner.push(
                    Row::with_children(tags)
                        .spacing(sp_xs)
                        .wrap()
                        .vertical_spacing(sp_xs),
                );
            }
            if !c.commit_subject.is_empty() {
                let head = if c.head_short.is_empty() {
                    "HEAD"
                } else {
                    c.head_short.as_str()
                };
                inner = inner.push(
                    text(elide_right(
                        &format!("{head} · {}", c.commit_subject),
                        inner_w - 24.0,
                        cap_px,
                    ))
                    .font(MONO)
                    .size(cap_px)
                    .color(color(t.text_faint())),
                );
            }
        }

        let fill = color(tone.alpha(if unseen { 0.13 } else { 0.035 }));
        let edge = color(tone.alpha(if unseen { 0.70 } else { 0.18 }));
        let radius = t.radius;
        rows = rows.push(
            container(inner)
                .padding(sp_sm)
                .width(Length::Fill)
                .style(move |_t| container::Style {
                    background: Some(fill.into()),
                    border: Border { color: edge, width: 1.0, radius: radius.into() },
                    ..Default::default()
                }),
        );
    }

    if filtered.is_empty() {
        rows = rows.push(
            text("no active repositories")
                .font(MONO)
                .size(body_sm_px)
                .color(color(t.text_faint())),
        );
    }

    let hint = format!("{unseen_count} unseen · click to inspect");
    let glow = (unseen_count > 0).then_some(t.cyan);
    glow_card(&ctx, "WHAT CHANGED", &hint, glow, rows.into())
}

pub fn view_projects<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let t = ctx.theme;
    let fs = t.font_scale;
    let cap_px = ctx.px(font::CAPTION);
    let body_sm_px = ctx.px(font::BODY_SMALL);
    let sp_sm = ctx.sp(spacing::SM);
    // `layout.rs` already passes the per-card width in `ctx.width`!
    let inner_w = (ctx.width - ctx.sp(spacing::XL) * 2.0).max(80.0);
    let row_inner_w = (inner_w - sp_sm * 2.0).max(60.0);
    let cap_char_w = cap_px * crate::widgets::elide::ADVANCE_EM;
    let body_char_w = body_sm_px * crate::widgets::elide::ADVANCE_EM;
    let max_name_w = (120.0 * fs).round().min((row_inner_w * 0.28).max(36.0));

    let projects = &ctx.snapshot.ai.projects;
    let any_blocked = projects
        .iter()
        .any(|p| project_status_label(&p.status) == "BLOCKED");

    let mut rows = column![].spacing(sp_sm).width(Length::Fill);

    for p in projects.iter().take(4) {
        let key = project_key(p).to_owned();
        let selected = ctx.project_filter == Some(key.as_str());
        let tone = project_tone(t, &p.status);
        let status_lbl = project_status_label(&p.status);
        let title_str = if p.project.is_empty() { key.as_str() } else { p.project.as_str() };

        let detail = {
            let mut d = String::new();
            match &p.git {
                Some(g) => {
                    d.push_str(if g.branch.is_empty() { "no branch" } else { g.branch.as_str() });
                    if g.dirty > 0 {
                        d.push_str(&format!(" · {} changed", g.dirty));
                    } else {
                        d.push_str(" · clean");
                    }
                    if g.ahead > 0 {
                        d.push_str(&format!(" · ↑{}", g.ahead));
                    }
                    if g.behind > 0 {
                        d.push_str(&format!(" · ↓{}", g.behind));
                    }
                    if g.conflicts > 0 {
                        d.push_str(&format!(" · {} conflicts", g.conflicts));
                    }
                }
                None => d.push_str("no branch · clean"),
            }
            d.push_str(" · ");
            d.push_str(&ci_label(p.ci.as_ref()));
            d
        };

        let name_elided = elide_middle(title_str, max_name_w, body_sm_px);
        let status_w = status_lbl.chars().count() as f32 * cap_char_w + ctx.sp(spacing::MD) * 2.0 + 2.0;
        let name_actual_w = name_elided.chars().count() as f32 * body_char_w;
        let agents_str = format!("{} AI", p.agents.len());
        let agents_w = agents_str.chars().count() as f32 * cap_char_w;
        let open_w = if p.cwd.is_empty() {
            0.0
        } else {
            4.0 * cap_char_w + ctx.sp(spacing::MD) * 2.0 + sp_sm + 2.0
        };
        let raw_detail_w = row_inner_w - status_w - name_actual_w - agents_w - open_w - sp_sm * 5.0 - 4.0;
        let detail_slot: Element<'a, Msg> = if raw_detail_w >= cap_char_w * 3.0 {
            container(
                text(elide_right(&detail, raw_detail_w, cap_px))
                    .font(MONO)
                    .size(cap_px)
                    .color(color(t.text_dim()))
                    .wrapping(Wrapping::None),
            )
            .width(Length::Fill)
            .clip(true)
            .into()
        } else {
            space::horizontal().into()
        };
        // Left clickable region toggles project filter; OPEN tag is a sibling so
        // clicking OPEN never also fires the row's filter toggle.
        let left_click = mouse_area(
            row![
                chip_tag(t, status_lbl, tone, 1.0, None, None),
                text(name_elided)
                    .font(MONO_BOLD)
                    .size(body_sm_px)
                    .color(color(t.foreground))
                    .wrapping(Wrapping::None),
                detail_slot,
                text(agents_str)
                    .font(MONO)
                    .size(cap_px)
                    .color(color(t.text_faint()))
                    .wrapping(Wrapping::None),
            ]
            .spacing(sp_sm)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .on_press(Msg::Filter(key))
        .interaction(mouse::Interaction::Pointer);

        let mut line = row![left_click]
            .spacing(sp_sm)
            .align_y(Alignment::Center)
            .width(Length::Fill);
        if !p.cwd.is_empty() {
            line = line.push(chip_tag(
                t,
                "OPEN",
                t.green,
                1.0,
                None,
                Some(Msg::OpenProject(p.cwd.clone())),
            ));
        }

        let fill = color(tone.alpha(if selected { 0.15 } else { 0.06 }));
        let edge = color(tone.alpha(if selected { 0.85 } else { 0.35 }));
        let border_w = if selected { 2.0 } else { 1.0 };
        let radius = t.radius;
        rows = rows.push(
            container(line)
                .padding(sp_sm)
                .width(Length::Fill)
                .style(move |_t| container::Style {
                    background: Some(fill.into()),
                    border: Border { color: edge, width: border_w, radius: radius.into() },
                    ..Default::default()
                }),
        );
    }

    if projects.is_empty() {
        rows = rows.push(
            text("no active repositories")
                .font(MONO)
                .size(body_sm_px)
                .color(color(t.text_faint())),
        );
    }

    let hint = format!("{} repos · click to filter", projects.len());
    let glow = any_blocked.then_some(t.red);
    glow_card(&ctx, "PROJECT HEALTH", &hint, glow, rows.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str, fp: &str, committed_at: i64) -> RepoHealth {
        RepoHealth {
            key: format!("~/{name}"),
            project: name.into(),
            repo_root: format!("~/{name}"),
            cwd: format!("~/{name}"),
            status: "changed".into(),
            changes: Some(RepoChanges {
                fingerprint: fp.into(),
                count: 2,
                untracked: 1,
                committed_at,
                head_short: "abc1234".into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn change_summary_and_ci_labels() {
        let c = RepoChanges { count: 204, untracked: 204, ..Default::default() };
        assert_eq!(change_summary(&c), "204 files · 204 new");

        let clean = RepoChanges { head_short: "68b396368".into(), ..Default::default() };
        assert_eq!(change_summary(&clean), "clean at 68b396368");

        let diff = RepoChanges { count: 1, staged: 1, test_files: 1, additions: 10, deletions: 3, ..Default::default() };
        assert_eq!(change_summary(&diff), "1 file · 1 staged · 1 test · +10/−3");

        assert_eq!(ci_label(None), "CI —");
        assert_eq!(
            ci_label(Some(&CiState { state: "in_progress".into(), stale: true, ..Default::default() })),
            "CI IN PROGRESS · STALE"
        );
    }

    #[test]
    fn visible_changes_keeps_expanded_row_after_marking_seen() {
        let projects = vec![
            repo("a", "fp-a", 100),
            repo("b", "fp-b", 400),
            repo("c", "fp-c", 300),
            repo("d", "fp-d", 200),
        ];
        let mut settings = DashboardSettings::default();
        settings.seen_changes.insert("~/a".into(), "fp-a".into());
        // "a" is oldest & already seen -> normally dropped from top 3
        let without_exp = visible_change_rows(&projects, &settings, None, None);
        assert_eq!(without_exp.iter().map(|p| p.project.as_str()).collect::<Vec<_>>(), ["b", "c", "d"]);
        // When expanded, "a" stays pinned in slot 3
        let with_exp = visible_change_rows(&projects, &settings, None, Some("~/a"));
        assert_eq!(with_exp.iter().map(|p| p.project.as_str()).collect::<Vec<_>>(), ["b", "c", "a"]);
    }

    #[test]
    fn filter_toggles_off_when_clicking_active_project() {
        let snap = infomarchy_core::Snapshot::default();
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let ctx = ViewCtx {
            snapshot: &snap,
            settings: &settings,
            theme: &theme,
            privacy: false,
            keyboard_available: false,
            now_ms: 0,
            anim: std::time::Instant::now(),
            width: 800.0,
            project_filter: Some("~/quant"),
            selected_pid: None,
        };
        let mut ui = RepoUi::default();
        assert_eq!(update(&mut ui, Msg::Filter("~/quant".into()), &ctx), Effect::ProjectFilter(None));
        assert_eq!(
            update(&mut ui, Msg::Filter("~/other".into()), &ctx),
            Effect::ProjectFilter(Some("~/other".into()))
        );
    }
}
