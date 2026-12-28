//! MACHINE (UI_SPEC §5.9): 2-col grid CPU · RAM · GPU0 · GPU1 · DISK / ·
//! DISK /home · NET dev · up, WAN/LAN + rates/ping footer. Privacy hides
//! WAN/LAN/SSID.

use iced::widget::column;
use iced::Element;

use crate::common::ViewCtx;
use crate::widgets::{card, meter};

pub fn view<'a, M: 'a>(ctx: ViewCtx<'a>) -> Element<'a, M> {
    let m = &ctx.snapshot.machine;
    let t = ctx.theme;
    let cpu = m.cpu.pct.unwrap_or(0.0);
    let cpu_tone = if cpu > 85.0 { t.red } else { t.blue };
    let ram_tone = if m.mem.pct > 90.0 { t.red } else { t.green };
    let mut col = column![
        meter(t, "CPU", &m.cpu.pct.map_or("—".into(), |p| format!("{p:.0}%")), (cpu / 100.0) as f32, cpu_tone),
        meter(t, "RAM", &format!("{:.0}%", m.mem.pct), (m.mem.pct / 100.0) as f32, ram_tone),
    ]
    .spacing(ctx.sp(6.0));
    for g in &m.gpus {
        let tone = if g.holder.as_deref().is_some_and(|h| !h.is_empty()) { t.magenta } else { t.green };
        col = col.push(meter(t, &format!("GPU{}", g.index), &format!("{:.0}%", g.util), (g.util / 100.0) as f32, tone));
    }
    for d in &m.disks {
        let tone = if d.pct > 90.0 { t.red } else { t.yellow };
        col = col.push(meter(t, &format!("DISK {}", d.mount), &format!("{:.0}%", d.pct), (d.pct / 100.0) as f32, tone));
    }
    let hint = if ctx.privacy { "privacy".to_owned() } else { ctx.snapshot.host.clone().unwrap_or_default() };
    card(t, "MACHINE", &hint, col.into())
}
