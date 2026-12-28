//! # Charts — owned by the **ui-charts** worker.
//!
//! USAGE & LIMITS (7-day trend Canvas + meters + forecast), ACTIVITY /
//! GITHUB / GITEA 7×24 interactive Canvas heatmaps (shared `heatmap`),
//! LOCAL AI controls, MACHINE (dual GPU), UPSTAIRS MACHINE, PROCESSES ·
//! BTOP + NVTOP, WHAT CHANGED + PROJECT HEALTH (`repo`).
//!
//! Contract with the shell: `view_*` render from [`ViewCtx`]; [`update`]
//! returns an [`Effect`]. Never import `crate::shell`. Canvas caches live in
//! [`State`]; call [`State::invalidate`] on palette change.

pub mod heatmap;
pub mod local_ai;
pub mod machine;
pub mod processes;
pub mod repo;
pub mod upstairs;
pub mod usage;

use iced::Element;

use crate::common::{Effect, ViewCtx};

#[derive(Debug, Default)]
pub struct State {
    pub usage: usage::UsageUi,
    pub activity: heatmap::HeatUi,
    pub github: heatmap::HeatUi,
    pub gitea: heatmap::HeatUi,
    pub processes: processes::ProcsUi,
    pub local_ai: local_ai::LocalAiUi,
}

impl State {
    /// Clear every canvas cache (theme switch, data change).
    pub fn invalidate(&mut self) {
        self.usage.cache.clear();
        self.activity.cache.clear();
        self.github.cache.clear();
        self.gitea.cache.clear();
    }
    /// `A` key: clear all heatmap filters.
    pub fn clear_heat_filters(&mut self) {
        for h in [&mut self.activity, &mut self.github, &mut self.gitea] {
            h.selected_cell = None;
            h.selected_series = None;
            h.cache.clear();
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Usage(usage::Msg),
    Heat(heatmap::Which, heatmap::Msg),
    Processes(processes::Msg),
    LocalAi(local_ai::Msg),
    Repo(repo::Msg),
}

pub fn update(state: &mut State, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::Usage(m) => usage::update(&mut state.usage, m, ctx),
        Msg::Heat(w, m) => {
            let ui = match w {
                heatmap::Which::Activity => &mut state.activity,
                heatmap::Which::Github => &mut state.github,
                heatmap::Which::Gitea => &mut state.gitea,
            };
            heatmap::update(ui, m, ctx)
        }
        Msg::Processes(m) => processes::update(&mut state.processes, m, ctx),
        Msg::LocalAi(m) => local_ai::update(&mut state.local_ai, m, ctx),
        Msg::Repo(m) => repo::update(m, ctx),
    }
}

pub fn view_usage<'a>(s: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    usage::view(&s.usage, ctx).map(Msg::Usage)
}
pub fn view_heatmap<'a>(s: &'a State, which: heatmap::Which, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let ui = match which {
        heatmap::Which::Activity => &s.activity,
        heatmap::Which::Github => &s.github,
        heatmap::Which::Gitea => &s.gitea,
    };
    heatmap::view(ui, which, ctx).map(move |m| Msg::Heat(which, m))
}
pub fn view_local_ai<'a>(s: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    local_ai::view(&s.local_ai, ctx).map(Msg::LocalAi)
}
pub fn view_machine<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    machine::view::<Msg>(ctx)
}
pub fn view_upstairs<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    upstairs::view::<Msg>(ctx)
}
pub fn view_processes<'a>(s: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    processes::view(&s.processes, ctx).map(Msg::Processes)
}
pub fn view_changes<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    repo::view_changes(ctx).map(Msg::Repo)
}
pub fn view_projects<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    repo::view_projects(ctx).map(Msg::Repo)
}
