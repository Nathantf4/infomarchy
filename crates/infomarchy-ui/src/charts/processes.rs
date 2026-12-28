//! PROCESSES · BTOP + NVTOP (UI_SPEC §5.11, Nathan's): 3:2 split. Left: CPU
//! pkg temp/freq/Vcore/board/load/governor, C0..Cn thread grid (10 cols)
//! with temps, FANS row, RAPL status, sortable virtualized table (PID,
//! PROGRAM, COMMAND, THR, USER, MEM, CPU%). Right: GPU rows, GPU proc table
//! (GPU, PID, TYPE GFX/CMP/C+G, PROGRAM, VRAM, SM%), legend.

use iced::widget::{column, text};
use iced::Element;
use infomarchy_core::theme::font;

use crate::common::{color, Effect, ViewCtx};
use crate::widgets::{card, MONO};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SortKey {
    #[default]
    Cpu,
    Mem,
}

#[derive(Debug, Default)]
pub struct ProcsUi {
    pub sort: SortKey,
    pub scroll: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Sort(SortKey),
    Scrolled(f32),
}

pub fn update(ui: &mut ProcsUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let _ = ctx;
    match msg {
        Msg::Sort(k) => ui.sort = k,
        Msg::Scrolled(y) => ui.scroll = y,
    }
    Effect::None
}

pub fn view<'a>(ui: &'a ProcsUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let p = &ctx.snapshot.machine.procs;
    let mut list: Vec<_> = p.list.iter().collect();
    match ui.sort {
        SortKey::Cpu => list.sort_by(|a, b| b.cpu.unwrap_or(0.0).total_cmp(&a.cpu.unwrap_or(0.0))),
        SortKey::Mem => list.sort_by_key(|r| std::cmp::Reverse(r.mem)),
    }
    let rows = list.into_iter().take(30).map(|r| {
        text(format!("{:>8} {:<16} {:>6.1}", r.pid, r.name, r.cpu.unwrap_or(0.0))).font(MONO).size(ctx.px(font::CAPTION))
            .color(color(ctx.theme.foreground)).into()
    });
    let hint = format!("{} procs · {} threads · click CPU%/MEM to sort", p.total, p.threads);
    card(ctx.theme, "PROCESSES · BTOP + NVTOP", &hint, column(rows).into())
}
