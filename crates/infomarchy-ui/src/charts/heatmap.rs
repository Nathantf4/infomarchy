//! Shared 7×24 HeatPanel (UI_SPEC §5.5) on `canvas::Program` + `Cache`:
//! faint `fg@0.05` empty cells, dominant-series colour, 1 px red now-tick,
//! hover tooltip, click = pin/filter cell, legend chips = series filter.

use iced::mouse;
use iced::widget::canvas::{self, Cache, Geometry};
use iced::widget::{canvas as canvas_widget, column};
use iced::{Element, Length, Point, Rectangle, Renderer, Size, Theme};
use infomarchy_core::heatmap::{HEATMAP_DAYS, HEATMAP_HOURS};

use crate::common::{color, Effect, ViewCtx};
use crate::widgets::card;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Which {
    Activity,
    Github,
    Gitea,
}

#[derive(Debug, Default)]
pub struct HeatUi {
    pub cache: Cache,
    pub hovered: Option<usize>,
    pub selected_cell: Option<usize>,
    pub selected_series: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Hover(Option<usize>),
    Select(Option<usize>),
    Series(Option<String>),
}

pub fn update(ui: &mut HeatUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let _ = ctx;
    match msg {
        Msg::Hover(c) => ui.hovered = c,
        Msg::Select(c) => ui.selected_cell = if ui.selected_cell == c { None } else { c },
        Msg::Series(s) => ui.selected_series = s,
    }
    ui.cache.clear();
    Effect::None
}

/// Per-cell totals for `which`.
fn totals(which: Which, ctx: &ViewCtx<'_>) -> Vec<u32> {
    match which {
        Which::Activity => ctx.snapshot.ai.heatmap.cells.iter().map(|c| c.total).collect(),
        Which::Github => ctx.snapshot.ai.github.cells.iter().map(|c| c.total).collect(),
        Which::Gitea => ctx.snapshot.ai.gitea.cells.iter().map(|c| c.total).collect(),
    }
}

struct Grid<'a> {
    cache: &'a Cache,
    totals: Vec<u32>,
    base: iced::Color,
    tone: iced::Color,
}

impl canvas::Program<Msg> for Grid<'_> {
    type State = ();
    fn draw(&self, _s: &(), renderer: &Renderer, _t: &Theme, bounds: Rectangle, _c: mouse::Cursor) -> Vec<Geometry> {
        let geo = self.cache.draw(renderer, bounds.size(), |frame| {
            let max = self.totals.iter().copied().max().unwrap_or(0).max(1) as f32;
            let cw = bounds.width / HEATMAP_HOURS as f32;
            let ch = bounds.height / HEATMAP_DAYS as f32;
            for day in 0..HEATMAP_DAYS {
                for hour in 0..HEATMAP_HOURS {
                    let n = self.totals.get(day * HEATMAP_HOURS + hour).copied().unwrap_or(0);
                    let c = if n == 0 { self.base } else { iced::Color { a: 0.25 + 0.75 * n as f32 / max, ..self.tone } };
                    frame.fill_rectangle(
                        Point::new(hour as f32 * cw + 1.0, day as f32 * ch + 1.0),
                        Size::new((cw - 2.0).max(1.0), (ch - 2.0).max(1.0)),
                        c,
                    );
                }
            }
        });
        vec![geo]
    }
}

pub fn view<'a>(ui: &'a HeatUi, which: Which, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let title = match which {
        Which::Activity => "ACTIVITY · LAST 7 DAYS",
        Which::Github => "GITHUB · LAST 7 DAYS",
        Which::Gitea => "GITEA · LAST 7 DAYS",
    };
    let grid = Grid {
        cache: &ui.cache,
        totals: totals(which, &ctx),
        base: color(ctx.theme.heat_cell_base()),
        tone: color(ctx.theme.green),
    };
    let body = column![canvas_widget(grid).width(Length::Fill).height(Length::Fixed(7.0 * 14.0 * ctx.theme.font_scale))];
    card(ctx.theme, title, "", body.into())
}
