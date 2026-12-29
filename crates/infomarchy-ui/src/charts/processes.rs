//! PROCESSES · BTOP + NVTOP (UI_SPEC §5.11, Nathan's): 3:2 split.
//! Left (BTOP): CPU package telemetry strip (PKG temp/crit, power, GHz avg/max,
//! Vcore, board/socket temps, load, governor), per-core live meter grid
//! (C0..Cn with utilization bar + core temp), FANS + RAPL strip, and sortable
//! scrollable process table (PID | PROGRAM | COMMAND | THR | USER | MEM | CPU%).
//! Right (NVTOP): multi-GPU header meters (`GPU0 · N gfx · M compute`), GPU
//! process table (`GPU | PID | TYPE [GFX/CMP/C+G] | PROGRAM | VRAM | SM%`), and
//! bottom legend (`GFX graphics · CMP compute · C+G both`).

use std::cmp::Ordering;

use iced::alignment::Horizontal;
use iced::mouse;
use iced::widget::text::Wrapping;
use iced::widget::{column, container, mouse_area, row, scrollable, space, text, Row};
use iced::{Alignment, Element, Length, Padding};
use infomarchy_core::machine::{GpuProc, GpuRow, ProcRow};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::OmarchyTheme;

use crate::charts::{
    chip_tag, divider_h, divider_v, elided_meter, fmt_bytes, mask_home_in_cmd, mini_bar,
    resolved_gpus, scroll_style, temp_text, temp_tone,
};
use crate::common::{color, Effect, ViewCtx};
use crate::widgets::card::{card_with_opts, CardOpts};
use crate::widgets::{elide_right, MONO, MONO_BOLD};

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

/// Sort processes identically to BTOP/QML:
/// - `Cpu`: highest CPU% first, tie-break by RSS bytes descending, then PID ascending.
/// - `Mem`: highest RSS bytes first, tie-break by CPU% descending, then PID ascending.
pub fn sort_procs(list: &[ProcRow], sort: SortKey) -> Vec<&ProcRow> {
    let mut rows: Vec<&ProcRow> = list.iter().collect();
    rows.sort_by(|a, b| match sort {
        SortKey::Cpu => b
            .cpu
            .unwrap_or(0.0)
            .total_cmp(&a.cpu.unwrap_or(0.0))
            .then_with(|| b.mem.cmp(&a.mem))
            .then_with(|| a.pid.cmp(&b.pid)),
        SortKey::Mem => b
            .mem
            .cmp(&a.mem)
            .then_with(|| b.cpu.unwrap_or(0.0).total_cmp(&a.cpu.unwrap_or(0.0)))
            .then_with(|| a.pid.cmp(&b.pid)),
    });
    rows
}

/// GPU process type colour (`InfoView.gpuTypeTone`):
/// `C+G` → yellow, `C` → magenta, `G` → cyan.
pub fn gpu_type_tone(theme: &OmarchyTheme, kind: &str) -> Rgba {
    let has_c = kind.contains('C');
    let has_g = kind.contains('G');
    if has_c && has_g {
        theme.yellow
    } else if has_c {
        theme.magenta
    } else {
        theme.cyan
    }
}

/// GPU process type display badge text (`G` → `GFX`, `C` → `CMP`, `C+G` → `C+G`).
pub fn gpu_type_label(kind: &str) -> &str {
    match kind {
        "G" => "GFX",
        "C" => "CMP",
        "" => "GFX",
        other => other,
    }
}

/// Strip leading executable token from `cmd` (matches QML `cmd.replace(/^\S+\s*/, "")`).
pub fn cmd_args_tail(cmd: &str) -> &str {
    let trimmed = cmd.trim_start();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => trimmed[idx..].trim_start(),
        None => "",
    }
}

/// Format an NVTOP GPU header meter's label and value strings.
pub fn format_nvtop_gpu_header(gpu: &GpuRow, gpu_procs: &[GpuProc]) -> (String, String) {
    let gfx = gpu_procs.iter().filter(|p| p.gpu == gpu.index && p.kind.contains('G')).count();
    let cmp = gpu_procs.iter().filter(|p| p.gpu == gpu.index && p.kind.contains('C')).count();
    let label = format!("GPU{} · {} gfx · {} compute", gpu.index, gfx, cmp);
    let mut parts = vec![
        format!("{:.0}%", gpu.util.round()),
        format!("{}/{}", fmt_bytes(gpu.mem_used), fmt_bytes(gpu.mem_total)),
        temp_text(gpu.temp),
    ];
    if let Some(p) = gpu.power {
        let lim = gpu.power_limit.unwrap_or(0.0);
        parts.push(format!("{:.0}/{:.0}W", p.round(), lim.round()));
    }
    if let Some(f) = gpu.fan {
        parts.push(format!("fan {:.0}%", f.round()));
    }
    if let Some(mhz) = gpu.mhz.filter(|v| *v > 0.0) {
        parts.push(format!("{:.0}MHz", mhz.round()));
    }
    (label, parts.join(" · "))
}

/// Choose symmetric column count for per-thread core grid (10 cols for 20
/// threads, 8 cols for 16 threads, clamped by available width).
pub fn core_grid_columns(thread_count: usize, avail_width: f32, fs: f32) -> usize {
    if thread_count == 0 {
        return 1;
    }
    let ideal = if thread_count == 16 {
        8
    } else {
        thread_count.clamp(1, 10)
    };
    let min_cell = (92.0 * fs).max(68.0);
    let max_fit = (avail_width / min_cell).floor().max(1.0) as usize;
    ideal.min(max_fit).max(1)
}

fn proc_bar<'a>(
    theme: &OmarchyTheme,
    fraction: f32,
    tone: Rgba,
    label: &str,
    total_w: f32,
    label_w: f32,
    row_h: f32,
) -> Element<'a, Msg> {
    let s = theme.spacing_scale * theme.font_scale;
    let font_px = theme.font_px(font::CAPTION);
    row![
        container(mini_bar(theme, fraction, tone, 0.08))
            .width(Length::Fill)
            .align_y(Alignment::Center),
        text(label.to_owned())
            .font(MONO)
            .size(font_px)
            .color(color(theme.foreground))
            .width(Length::Fixed(label_w))
            .align_x(Horizontal::Right)
            .wrapping(Wrapping::None),
    ]
    .spacing(spacing::SM * s)
    .width(Length::Fixed(total_w))
    .height(Length::Fixed(row_h))
    .align_y(Alignment::Center)
    .into()
}

fn proc_header<'a>(
    theme: &OmarchyTheme,
    label: String,
    width: Length,
    align: Horizontal,
    sort_target: Option<SortKey>,
    active_sort: SortKey,
) -> Element<'a, Msg> {
    let is_active = sort_target.is_some_and(|k| k == active_sort);
    let col = if is_active { theme.cyan } else { theme.text_faint() };
    let t = text(label)
        .font(MONO_BOLD)
        .size(theme.font_px(font::CAPTION))
        .color(color(col))
        .width(width)
        .align_x(align);
    match sort_target {
        Some(k) => mouse_area(t)
            .on_press(Msg::Sort(k))
            .interaction(mouse::Interaction::Pointer)
            .into(),
        None => t.into(),
    }
}

pub fn view<'a>(ui: &'a ProcsUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let t = ctx.theme;
    let fs = t.font_scale;
    let s = t.spacing_scale * fs;
    let cap_px = ctx.px(font::CAPTION);
    let body_sm_px = ctx.px(font::BODY_SMALL);
    let row_h = (18.0 * fs).round().max(15.0);

    let m = &ctx.snapshot.machine;
    let p = &m.procs;
    let cd = &m.cpu_detail;
    let gpus = resolved_gpus(m);
    let gpu_procs = &m.gpu_procs;

    // Column widths (adapt slightly for portrait widths like 1440px DP-1 so
    // PROGRAM/COMMAND never starve or wrap).
    let narrow = ctx.width < 1200.0 * fs;
    let col_pid = ((if narrow { 48.0 } else { 56.0 }) * fs).round();
    let col_name = ((if narrow { 92.0 } else { 110.0 }) * fs).round();
    let col_user = ((if narrow { 54.0 } else { 64.0 }) * fs).round();
    let col_thr = (32.0 * fs).round();
    let col_mem = ((if narrow { 54.0 } else { 62.0 }) * fs).round();
    let col_cpu = ((if narrow { 96.0 } else { 110.0 }) * fs).round();
    let col_type = (42.0 * fs).round();
    let col_gpu = (22.0 * fs).round();
    let col_sm = ((if narrow { 72.0 } else { 90.0 }) * fs).round();
    let bar_label_w = ((if narrow { 36.0 } else { 42.0 }) * fs).round();
    let sb_gutter = (14.0 * fs).round();
    let sp_md = spacing::MD * s;
    let sp_sm = spacing::SM * s;
    let sp_xs = spacing::XS * s;
    let sp_lg = spacing::LG * s;
    let sp_xl = spacing::XL * s;

    let inner_w = (ctx.width - sp_xl * 2.0 - sp_xl * 2.0 - 1.0).max(320.0);
    let btop_w = inner_w * 0.60;
    let nvtop_w = inner_w * 0.40;
    let cmd_w = (btop_w - col_pid - col_name - col_thr - col_user - col_mem - col_cpu - sp_md * 6.0 - sb_gutter - 8.0).max(40.0);
    let gpu_prog_w = (nvtop_w - col_gpu - col_pid - col_type - col_mem - col_sm - sp_md * 5.0 - sb_gutter - 8.0).max(36.0);

    // ---- LEFT (BTOP): CPU package header (strictly single-line, elided on narrow/portrait) ----
    let cap_char_w = cap_px * crate::widgets::elide::ADVANCE_EM;
    let gov = cd.governor.as_deref().unwrap_or("");
    let gov_w = if gov.is_empty() {
        0.0
    } else {
        gov.chars().count() as f32 * cap_char_w + sp_sm
    };
    let cpu_budget = (btop_w - gov_w - 4.0).max(80.0);

    let pkg_str = match cd.temp_crit {
        Some(crit) if crit > 0.0 => format!("PKG {}/{:.0}°", temp_text(cd.pkg_temp), crit.round()),
        _ => format!("PKG {}", temp_text(cd.pkg_temp)),
    };
    let (pwr_str, pwr_col) = match cd.power {
        Some(w) if w.is_finite() => (format!("{:.0}W pkg", w.round()), t.foreground),
        _ => ("power —".to_owned(), t.text_faint()),
    };
    let freq_str = match cd.mhz_avg {
        Some(avg) if avg > 0.0 => {
            let max = cd.mhz_max.unwrap_or(avg);
            format!("{:.2} GHz avg · {:.2} max", avg / 1000.0, max / 1000.0)
        }
        _ => "—".to_owned(),
    };

    // Ordered by priority so portrait DP-1 drops trailing secondary fields
    // cleanly instead of wrapping onto 2 lines.
    let mut cpu_tokens: Vec<(String, Rgba, bool)> = vec![
        ("CPU".to_owned(), t.cyan, true),
        (pkg_str, temp_tone(t, cd.pkg_temp), true),
        (pwr_str, pwr_col, false),
        (freq_str, t.foreground, false),
    ];
    for v in &cd.volts {
        cpu_tokens.push((format!("{} {:.3}V", v.label, v.v), t.foreground, false));
    }
    for bt in &cd.board_temps {
        cpu_tokens.push((format!("{} {}", bt.label, temp_text(Some(bt.c))), t.text_dim(), false));
    }
    if !m.cpu.load.is_empty() {
        let load_str = m
            .cpu
            .load
            .iter()
            .take(3)
            .map(|v| format!("{v:.2}"))
            .collect::<Vec<_>>()
            .join(" ");
        cpu_tokens.push((format!("load {load_str}"), t.text_dim(), false));
    }

    let mut cpu_strip_items: Vec<Element<'a, Msg>> = Vec::new();
    let mut used_w = 0.0_f32;
    for (idx, (tok, col, bold)) in cpu_tokens.into_iter().enumerate() {
        let gap_w = if idx == 0 { 0.0 } else { sp_lg };
        let w = tok.chars().count() as f32 * cap_char_w;
        if idx >= 2 && used_w + gap_w + w > cpu_budget {
            let rem = cpu_budget - used_w - gap_w;
            if rem >= cap_char_w * 5.0 {
                let elided = elide_right(&tok, rem, cap_px);
                cpu_strip_items.push(
                    text(elided)
                        .font(if bold { MONO_BOLD } else { MONO })
                        .size(cap_px)
                        .color(color(col))
                        .wrapping(Wrapping::None)
                        .into(),
                );
            }
            break;
        }
        used_w += gap_w + w;
        cpu_strip_items.push(
            text(tok)
                .font(if bold { MONO_BOLD } else { MONO })
                .size(cap_px)
                .color(color(col))
                .wrapping(Wrapping::None)
                .into(),
        );
    }

    let cpu_header_row = container(
        row![
            Row::with_children(cpu_strip_items)
                .spacing(sp_lg)
                .align_y(Alignment::Center),
            space::horizontal(),
            text(gov.to_owned())
                .font(MONO)
                .size(cap_px)
                .color(color(t.text_faint()))
                .wrapping(Wrapping::None),
        ]
        .spacing(sp_sm)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .width(Length::Fill)
    .clip(true);

    // ---- LEFT (BTOP): Per-core thread grid (C0..Cn) ----
    let mut btop_col = column![cpu_header_row]
        .spacing(sp_xs)
        .width(Length::FillPortion(3))
        .height(Length::Fill);
    if !cd.threads.is_empty() {
        let cols = core_grid_columns(cd.threads.len(), btop_w, fs);
        let mut grid_rows = column![].spacing(sp_xs).width(Length::Fill);
        let core_label_w = (24.0 * fs).round();
        for chunk in cd.threads.chunks(cols) {
            let mut r = row![].spacing(sp_sm).width(Length::Fill);
            for th in chunk {
                let pct = th.pct.clamp(0.0, 100.0);
                let bar_tone = if pct > 90.0 {
                    t.red
                } else if pct > 50.0 {
                    t.yellow
                } else {
                    t.green
                };
                let val_str = format!("{:.0}% {}", pct.round(), temp_text(th.temp));
                let cell = row![
                    text(format!("C{}", th.id))
                        .font(MONO)
                        .size(cap_px)
                        .color(color(t.text_faint()))
                        .width(Length::Fixed(core_label_w)),
                    container(mini_bar(t, (pct / 100.0) as f32, bar_tone, 0.08))
                        .width(Length::Fill)
                        .align_y(Alignment::Center),
                    text(val_str)
                        .font(MONO)
                        .size(cap_px)
                        .color(color(temp_tone(t, th.temp))),
                ]
                .spacing(sp_xs)
                .align_y(Alignment::Center)
                .width(Length::FillPortion(1))
                .height(Length::Fixed(row_h));
                r = r.push(cell);
            }
            for _ in chunk.len()..cols {
                r = r.push(space().width(Length::FillPortion(1)).height(row_h));
            }
            grid_rows = grid_rows.push(r);
        }
        btop_col = btop_col.push(grid_rows);
    }

    // ---- LEFT (BTOP): FANS + RAPL strip (strictly single-line, never wraps RAPL) ----
    if !cd.fans.is_empty() || cd.power.is_none() {
        let mut fan_items: Vec<Element<'a, Msg>> = Vec::new();
        let mut fans_used_w = 0.0_f32;
        let fans_budget = (btop_w - 4.0).max(80.0);
        if !cd.fans.is_empty() {
            fan_items.push(
                text("FANS")
                    .font(MONO_BOLD)
                    .size(cap_px)
                    .color(color(t.cyan))
                    .wrapping(Wrapping::None)
                    .into(),
            );
            fans_used_w += 4.0 * cap_char_w;
            for f in &cd.fans {
                let rpm = f.rpm.map_or("—".to_owned(), |r| format!("{:.0}", r.round()));
                let label = match f.pwm_pct {
                    Some(pwm) => format!("{} {rpm} rpm · {:.0}%", f.label, pwm.round()),
                    None => format!("{} {rpm} rpm", f.label),
                };
                let w = label.chars().count() as f32 * cap_char_w;
                if fans_used_w + sp_lg + w > fans_budget {
                    let rem = fans_budget - fans_used_w - sp_lg;
                    if rem >= cap_char_w * 6.0 {
                        let col = if f.pwm_pct.is_some_and(|p| p >= 100.0) {
                            t.yellow
                        } else {
                            t.foreground
                        };
                        fan_items.push(
                            text(elide_right(&label, rem, cap_px))
                                .font(MONO)
                                .size(cap_px)
                                .color(color(col))
                                .wrapping(Wrapping::None)
                                .into(),
                        );
                        fans_used_w = fans_budget;
                    }
                    break;
                }
                fans_used_w += sp_lg + w;
                let col = if f.pwm_pct.is_some_and(|p| p >= 100.0) {
                    t.yellow
                } else {
                    t.foreground
                };
                fan_items.push(
                    text(label)
                        .font(MONO)
                        .size(cap_px)
                        .color(color(col))
                        .wrapping(Wrapping::None)
                        .into(),
                );
            }
        }
        let rapl_avail = (btop_w - fans_used_w - sp_md - 4.0).max(0.0);
        let mut fan_row = row![
            Row::with_children(fan_items)
                .spacing(sp_lg)
                .align_y(Alignment::Center),
        ]
        .spacing(sp_sm)
        .align_y(Alignment::Center)
        .width(Length::Fill);
        if cd.power.is_none() && rapl_avail >= cap_char_w * 8.0 {
            let rapl_txt = elide_right("power: RAPL needs read access", rapl_avail, cap_px);
            fan_row = fan_row.push(space::horizontal()).push(
                text(rapl_txt)
                    .font(MONO)
                    .size(cap_px)
                    .color(color(t.text_faint()))
                    .wrapping(Wrapping::None),
            );
        }
        btop_col = btop_col.push(container(fan_row).width(Length::Fill).clip(true));
    }

    btop_col = btop_col.push(divider_h(t));

    // ---- LEFT (BTOP): Process table header ----
    let mem_hdr = if ui.sort == SortKey::Mem { "MEM▾" } else { "MEM" };
    let cpu_hdr = if ui.sort == SortKey::Cpu { "CPU%▾" } else { "CPU%" };
    let table_header = container(
        row![
            proc_header(t, "PID".into(), Length::Fixed(col_pid), Horizontal::Right, None, ui.sort),
            proc_header(t, "PROGRAM".into(), Length::Fixed(col_name), Horizontal::Left, None, ui.sort),
            proc_header(t, "COMMAND".into(), Length::Fill, Horizontal::Left, None, ui.sort),
            proc_header(t, "THR".into(), Length::Fixed(col_thr), Horizontal::Right, None, ui.sort),
            proc_header(t, "USER".into(), Length::Fixed(col_user), Horizontal::Left, None, ui.sort),
            proc_header(t, mem_hdr.into(), Length::Fixed(col_mem), Horizontal::Right, Some(SortKey::Mem), ui.sort),
            proc_header(t, cpu_hdr.into(), Length::Fixed(col_cpu), Horizontal::Right, Some(SortKey::Cpu), ui.sort),
        ]
        .spacing(sp_md)
        .width(Length::Fill)
        .align_y(Alignment::Center),
    )
    .padding(Padding { right: sb_gutter, ..Default::default() })
    .width(Length::Fill);
    btop_col = btop_col.push(table_header);

    // ---- LEFT (BTOP): Sorted scrollable process list ----
    let sorted = sort_procs(&p.list, ui.sort);
    let cores = m.cpu.cores.max(1);
    let scale_cores = cores.min(4) as f64;
    let rendered_count = sorted.len().min(150);
    let proc_rows: Vec<Element<'a, Msg>> = sorted
        .into_iter()
        .take(rendered_count)
        .map(|pr| {
            let is_running = pr.state == "R";
            let name_col = if is_running { t.green } else { t.foreground };
            let name_font = if is_running { MONO_BOLD } else { MONO };
            let cmd = mask_home_in_cmd(&pr.cmd, ctx.privacy);
            let user_str = if ctx.privacy {
                "—".to_owned()
            } else {
                elide_right(&pr.user, col_user, cap_px)
            };
            let mem_col = if pr.mem_pct > 10.0 { t.yellow } else { t.foreground };
            let cpu_val = pr.cpu.unwrap_or(0.0);
            let cpu_label = pr.cpu.map_or("—".to_owned(), |c| format!("{c:.1}"));
            let cpu_frac = (cpu_val / 100.0 / scale_cores).clamp(0.0, 1.0) as f32;
            let cpu_tone = if cpu_val > 90.0 {
                t.red
            } else if cpu_val > 30.0 {
                t.yellow
            } else {
                t.green
            };
            container(
                row![
                    text(pr.pid.to_string())
                        .font(MONO)
                        .size(cap_px)
                        .color(color(t.text_faint()))
                        .width(Length::Fixed(col_pid))
                        .align_x(Horizontal::Right)
                        .wrapping(Wrapping::None),
                    text(elide_right(&pr.name, col_name, cap_px))
                        .font(name_font)
                        .size(cap_px)
                        .color(color(name_col))
                        .width(Length::Fixed(col_name))
                        .wrapping(Wrapping::None),
                    text(elide_right(&cmd, cmd_w, cap_px))
                        .font(MONO)
                        .size(cap_px)
                        .color(color(t.text_dim()))
                        .width(Length::Fill)
                        .wrapping(Wrapping::None),
                    text(pr.threads.to_string())
                        .font(MONO)
                        .size(cap_px)
                        .color(color(t.text_faint()))
                        .width(Length::Fixed(col_thr))
                        .align_x(Horizontal::Right)
                        .wrapping(Wrapping::None),
                    text(user_str)
                        .font(MONO)
                        .size(cap_px)
                        .color(color(t.text_faint()))
                        .width(Length::Fixed(col_user))
                        .wrapping(Wrapping::None),
                    text(fmt_bytes(pr.mem))
                        .font(MONO)
                        .size(cap_px)
                        .color(color(mem_col))
                        .width(Length::Fixed(col_mem))
                        .align_x(Horizontal::Right)
                        .wrapping(Wrapping::None),
                    proc_bar(t, cpu_frac, cpu_tone, &cpu_label, col_cpu, bar_label_w, row_h),
                ]
                .spacing(sp_md)
                .width(Length::Fill)
                .height(Length::Fixed(row_h))
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fixed(row_h))
            .clip(true)
            .into()
        })
        .collect();

    // Fill all available card height (portrait DP-1 + landscape DP-3) while
    // keeping a right gutter so the scrollbar NEVER covers the CPU% digits.
    let proc_scroll = scrollable(
        container(column(proc_rows).width(Length::Fill))
            .padding(Padding { right: sb_gutter, ..Default::default() })
            .width(Length::Fill),
    )
    .direction(scrollable::Direction::Vertical(
        scrollable::Scrollbar::new()
            .width((8.0 * fs).round())
            .scroller_width((5.0 * fs).round())
            .margin(2.0),
    ))
    .style(scroll_style(t))
    .width(Length::Fill)
    .height(Length::Fill)
    .on_scroll(|vp| Msg::Scrolled(vp.absolute_offset().y));
    btop_col = btop_col.push(proc_scroll);

    // ---- RIGHT (NVTOP): Multi-GPU headers + GPU process table + legend ----
    let mut nvtop_col = column![]
        .spacing(sp_xs)
        .width(Length::FillPortion(2))
        .height(Length::Fill);
    for g in &gpus {
        let (lbl, val) = format_nvtop_gpu_header(g, gpu_procs);
        let tone = if g.util > 85.0 { t.red } else { t.magenta };
        nvtop_col = nvtop_col.push(elided_meter(
            t,
            &lbl,
            &val,
            (g.util / 100.0) as f32,
            tone,
            nvtop_w,
        ));
    }

    let gpu_table_hdr = container(
        row![
            proc_header(t, "GPU".into(), Length::Fixed(col_gpu), Horizontal::Left, None, ui.sort),
            proc_header(t, "PID".into(), Length::Fixed(col_pid), Horizontal::Right, None, ui.sort),
            proc_header(t, "TYPE".into(), Length::Fixed(col_type), Horizontal::Left, None, ui.sort),
            proc_header(t, "PROGRAM".into(), Length::Fill, Horizontal::Left, None, ui.sort),
            proc_header(t, "VRAM".into(), Length::Fixed(col_mem), Horizontal::Right, None, ui.sort),
            proc_header(t, "SM%".into(), Length::Fixed(col_sm), Horizontal::Right, None, ui.sort),
        ]
        .spacing(sp_md)
        .width(Length::Fill)
        .align_y(Alignment::Center),
    )
    .padding(Padding { top: sp_xs, right: sb_gutter, ..Default::default() })
    .width(Length::Fill);
    nvtop_col = nvtop_col.push(gpu_table_hdr);

    if gpu_procs.is_empty() {
        let empty = if gpus.is_empty() {
            "no NVIDIA GPU"
        } else {
            "no GPU processes"
        };
        nvtop_col = nvtop_col.push(
            container(text(empty).font(MONO).size(body_sm_px).color(color(t.text_faint())))
                .height(Length::Fill),
        );
    } else {
        let mut gpu_sorted: Vec<&GpuProc> = gpu_procs.iter().collect();
        gpu_sorted.sort_by(|a, b| {
            a.gpu
                .cmp(&b.gpu)
                .then_with(|| b.vram.unwrap_or(0).cmp(&a.vram.unwrap_or(0)))
                .then_with(|| match (b.sm, a.sm) {
                    (Some(x), Some(y)) => x.total_cmp(&y),
                    (Some(_), None) => Ordering::Greater,
                    (None, Some(_)) => Ordering::Less,
                    (None, None) => Ordering::Equal,
                })
                .then_with(|| a.pid.cmp(&b.pid))
        });

        let gpu_rows: Vec<Element<'a, Msg>> = gpu_sorted
            .into_iter()
            .take(60)
            .map(|gp| {
                let tone = gpu_type_tone(t, &gp.kind);
                let badge = chip_tag(t, gpu_type_label(&gp.kind), tone, 1.0, None, None);
                let masked_cmd = mask_home_in_cmd(&gp.cmd, ctx.privacy);
                let tail = cmd_args_tail(&masked_cmd);
                let prog = if tail.is_empty() {
                    gp.name.clone()
                } else {
                    format!("{}  {tail}", gp.name)
                };
                let vram_str = gp.vram.map_or("—".to_owned(), fmt_bytes);
                let sm_label = gp.sm.map_or("—".to_owned(), |v| format!("{:.0}%", v.round()));
                let sm_frac = (gp.sm.unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32;
                container(
                    row![
                        text(gp.gpu.to_string())
                            .font(MONO)
                            .size(cap_px)
                            .color(color(t.text_faint()))
                            .width(Length::Fixed(col_gpu))
                            .wrapping(Wrapping::None),
                        text(gp.pid.to_string())
                            .font(MONO)
                            .size(cap_px)
                            .color(color(t.text_faint()))
                            .width(Length::Fixed(col_pid))
                            .align_x(Horizontal::Right)
                            .wrapping(Wrapping::None),
                        container(badge)
                            .width(Length::Fixed(col_type))
                            .align_y(Alignment::Center),
                        text(elide_right(&prog, gpu_prog_w, cap_px))
                            .font(MONO)
                            .size(cap_px)
                            .color(color(t.foreground))
                            .width(Length::Fill)
                            .wrapping(Wrapping::None),
                        text(vram_str)
                            .font(MONO)
                            .size(cap_px)
                            .color(color(t.foreground))
                            .width(Length::Fixed(col_mem))
                            .align_x(Horizontal::Right)
                            .wrapping(Wrapping::None),
                        proc_bar(t, sm_frac, tone, &sm_label, col_sm, bar_label_w, row_h),
                    ]
                    .spacing(sp_md)
                    .width(Length::Fill)
                    .height(Length::Fixed(row_h))
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .height(Length::Fixed(row_h))
                .clip(true)
                .into()
            })
            .collect();

        let gpu_scroll = scrollable(
            container(column(gpu_rows).spacing(2.0).width(Length::Fill))
                .padding(Padding { right: sb_gutter, ..Default::default() })
                .width(Length::Fill),
        )
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width((8.0 * fs).round())
                .scroller_width((5.0 * fs).round())
                .margin(2.0),
        ))
        .style(scroll_style(t))
        .width(Length::Fill)
        .height(Length::Fill);
        nvtop_col = nvtop_col.push(gpu_scroll);
    }

    // Bottom legend: GFX graphics · CMP compute · C+G both
    let legend = row![
        chip_tag(t, "GFX", t.cyan, 1.0, None, None),
        text("graphics").font(MONO).size(cap_px).color(color(t.text_faint())),
        chip_tag(t, "CMP", t.magenta, 1.0, None, None),
        text("compute").font(MONO).size(cap_px).color(color(t.text_faint())),
        chip_tag(t, "C+G", t.yellow, 1.0, None, None),
        text("both").font(MONO).size(cap_px).color(color(t.text_faint())),
    ]
    .spacing(sp_md)
    .align_y(Alignment::Center);
    nvtop_col = nvtop_col.push(legend);

    let body = row![btop_col, divider_v(t), nvtop_col]
        .spacing(sp_xl)
        .width(Length::Fill)
        .height(Length::Fill);

    let hint = format!(
        "{} procs · {} threads · click CPU%/MEM to sort",
        p.total, p.threads
    );
    card_with_opts(
        t,
        "PROCESSES · BTOP + NVTOP",
        &hint,
        CardOpts { fill_height: true, ..Default::default() },
        body.into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_stub(pid: i32, name: &str, cpu: Option<f64>, mem: u64) -> ProcRow {
        ProcRow {
            pid,
            name: name.to_owned(),
            cpu,
            mem,
            ..Default::default()
        }
    }

    #[test]
    fn btop_sort_cpu_and_mem_with_tie_breakers() {
        let procs = vec![
            row_stub(10, "idle", Some(0.0), 500),
            row_stub(20, "rustc", Some(198.4), 283_000_000),
            row_stub(30, "bigmem", Some(1.0), 1_500_000_000),
            row_stub(40, "tied_hi_mem", Some(50.0), 900_000),
            row_stub(50, "tied_lo_mem", Some(50.0), 100_000),
            row_stub(60, "null_cpu", None, 2_000),
        ];

        let by_cpu: Vec<i32> = sort_procs(&procs, SortKey::Cpu).into_iter().map(|r| r.pid).collect();
        assert_eq!(by_cpu, vec![20, 40, 50, 30, 60, 10]);

        let by_mem: Vec<i32> = sort_procs(&procs, SortKey::Mem).into_iter().map(|r| r.pid).collect();
        assert_eq!(by_mem, vec![30, 20, 40, 50, 60, 10]);
    }

    #[test]
    fn nvtop_gpu_header_formats_dual_gpu_counts_and_telemetry() {
        let gpu0 = GpuRow {
            index: 0,
            name: "NVIDIA GeForce RTX 2070 SUPER".into(),
            util: 30.0,
            mem_used: 1_503_238_553,
            mem_total: 8 * 1024 * 1024 * 1024,
            temp: Some(42.0),
            power: Some(85.0),
            power_limit: Some(240.0),
            fan: Some(100.0),
            mhz: Some(2025.0),
            ..Default::default()
        };
        let gpu1 = GpuRow {
            index: 1,
            name: "NVIDIA GeForce RTX 2070".into(),
            util: 0.0,
            mem_used: 2 * 1024 * 1024,
            mem_total: 8 * 1024 * 1024 * 1024,
            temp: Some(32.0),
            power: Some(13.0),
            power_limit: Some(215.0),
            fan: Some(100.0),
            mhz: Some(300.0),
            ..Default::default()
        };
        let procs = vec![
            GpuProc { gpu: 0, pid: 1, kind: "G".into(), ..Default::default() },
            GpuProc { gpu: 0, pid: 2, kind: "C+G".into(), ..Default::default() },
            GpuProc { gpu: 0, pid: 3, kind: "C".into(), ..Default::default() },
        ];
        let (l0, v0) = format_nvtop_gpu_header(&gpu0, &procs);
        assert_eq!(l0, "GPU0 · 2 gfx · 2 compute");
        assert_eq!(v0, "30% · 1.4G/8.0G · 42° · 85/240W · fan 100% · 2025MHz");

        let (l1, v1) = format_nvtop_gpu_header(&gpu1, &procs);
        assert_eq!(l1, "GPU1 · 0 gfx · 0 compute");
        assert_eq!(v1, "0% · 2.0M/8.0G · 32° · 13/215W · fan 100% · 300MHz");
    }

    #[test]
    fn gpu_type_badges_and_tones() {
        let theme = OmarchyTheme::default();
        assert_eq!(gpu_type_label("G"), "GFX");
        assert_eq!(gpu_type_label("C"), "CMP");
        assert_eq!(gpu_type_label("C+G"), "C+G");
        assert_eq!(gpu_type_tone(&theme, "G"), theme.cyan);
        assert_eq!(gpu_type_tone(&theme, "C"), theme.magenta);
        assert_eq!(gpu_type_tone(&theme, "C+G"), theme.yellow);
        assert_eq!(cmd_args_tail("Hyprland --watchdog-fd 4"), "--watchdog-fd 4");
        assert_eq!(cmd_args_tail("Hyprland"), "");
    }

    #[test]
    fn core_grid_column_selection() {
        assert_eq!(core_grid_columns(20, 1200.0, 1.0), 10);
        assert_eq!(core_grid_columns(16, 1200.0, 1.0), 8);
        assert_eq!(core_grid_columns(8, 1200.0, 1.0), 8);
        assert_eq!(core_grid_columns(20, 400.0, 1.0), 4);
    }
}
