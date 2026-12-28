//! MACHINE (UI_SPEC §5.9): 2-column grid of CPU · RAM · GPU0 · GPU1 ·
//! DISK / · DISK /home · NET/WIFI meters, plus WAN/LAN and rate/ping/battery
//! footer lines. Privacy mode masks host/user, WAN/LAN IPs, Wi-Fi SSID, and
//! `/home/<user>` mounts.

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length};
use infomarchy_core::machine::{GpuRow, NetStats};
use infomarchy_core::theme::{font, spacing};
use infomarchy_core::Snapshot;

use crate::charts::{
    display_path, elided_meter, fmt_bytes, fmt_dur, fmt_pct, fmt_rate, resolved_gpus,
    short_gpu_name, temp_text,
};
use crate::common::{color, ViewCtx};
use crate::widgets::{card, elide_middle, MONO, MONO_BOLD};

/// Machine card header hint (`InfoView.machineHint`).
pub fn machine_hint(snap: &Snapshot, privacy: bool) -> String {
    let up = format!("up {}", fmt_dur(snap.machine.uptime.unwrap_or(0.0)));
    if privacy {
        return format!("privacy · {up}");
    }
    let host = snap.host.as_deref().unwrap_or("");
    let who = match snap.user.as_deref().filter(|u| !u.is_empty()) {
        Some(u) if !host.is_empty() => format!("{u}@{host}"),
        Some(u) => u.to_owned(),
        None => host.to_owned(),
    };
    if who.is_empty() {
        up
    } else {
        format!("{who} · {up}")
    }
}

/// Format a GPU row for the MACHINE card (dual-GPU parity with Nathan's desk).
pub fn format_machine_gpu(g: &GpuRow) -> (String, String, f32) {
    let short = short_gpu_name(&g.name, true);
    let label = if short.is_empty() {
        format!("GPU{}", g.index)
    } else {
        format!("GPU{} {short}", g.index)
    };
    let holder = g
        .holder
        .as_deref()
        .filter(|h| !h.is_empty())
        .unwrap_or("free");
    let value = format!(
        "{:.0}% · {}/{} · {} · {holder}",
        g.util.round(),
        fmt_bytes(g.mem_used),
        fmt_bytes(g.mem_total),
        temp_text(g.temp),
    );
    let frac = if g.mem_total > 0 {
        (g.mem_used as f64 / g.mem_total as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    (label, value, frac)
}

/// Format network meter label (`InfoView.wifiLabel`).
pub fn net_label(net: &NetStats, privacy: bool) -> String {
    if !net.wireless {
        let dev = if net.dev.is_empty() { "—" } else { net.dev.as_str() };
        return format!("NET {dev}");
    }
    if privacy {
        "WIFI".to_owned()
    } else {
        match net.ssid.as_deref().filter(|s| !s.is_empty()) {
            Some(ssid) => format!("WIFI {ssid}"),
            None => "WIFI".to_owned(),
        }
    }
}

pub fn view<'a, M: 'a>(ctx: ViewCtx<'a>) -> Element<'a, M> {
    let m = &ctx.snapshot.machine;
    let t = ctx.theme;
    let cap_px = ctx.px(font::CAPTION);
    let sp_sm = ctx.sp(spacing::SM);
    let sp_md = ctx.sp(spacing::MD);
    let sp_lg = ctx.sp(spacing::LG);
    let inner_w = (ctx.width - ctx.sp(spacing::XL) * 2.0).max(240.0);
    let half_w = ((inner_w - sp_lg) / 2.0).max(100.0);

    // Build all meters in exact QML order, then lay out in 2-column rows.
    let mut meters: Vec<Element<'a, M>> = Vec::new();

    // 1. CPU
    let cpu_pct = m.cpu.pct.unwrap_or(0.0);
    let load0 = m.cpu.load.first().copied().unwrap_or(0.0);
    let mut cpu_val = format!("{} · {load0:.2}", fmt_pct(m.cpu.pct));
    if let Some(temp) = m.temp.filter(|v| *v > 0.0) {
        cpu_val.push_str(&format!(" · {:.0}°", temp.round()));
    }
    let cpu_tone = if cpu_pct > 85.0 { t.red } else { t.blue };
    meters.push(elided_meter(
        t,
        "CPU",
        &cpu_val,
        (cpu_pct / 100.0) as f32,
        cpu_tone,
        half_w,
    ));

    // 2. RAM
    let ram_val = format!(
        "{}/{} · {}",
        fmt_bytes(m.mem.used),
        fmt_bytes(m.mem.total),
        fmt_pct(Some(m.mem.pct))
    );
    let ram_tone = if m.mem.pct > 90.0 { t.red } else { t.green };
    meters.push(elided_meter(
        t,
        "RAM",
        &ram_val,
        (m.mem.pct / 100.0) as f32,
        ram_tone,
        half_w,
    ));

    // 3. GPUs (dual-GPU side-by-side)
    for g in resolved_gpus(m) {
        let (lbl, val, frac) = format_machine_gpu(&g);
        let tone = if g.holder.as_deref().is_some_and(|h| !h.is_empty()) {
            t.magenta
        } else {
            t.green
        };
        meters.push(elided_meter(t, &lbl, &val, frac, tone, half_w));
    }

    // 4. Disks (up to 2)
    for d in m.disks.iter().take(2) {
        let lbl = format!("DISK {}", display_path(&d.mount, ctx.privacy));
        let val = format!(
            "{}/{} · {}",
            fmt_bytes(d.used),
            fmt_bytes(d.size),
            fmt_pct(Some(d.pct))
        );
        let tone = if d.pct > 90.0 { t.red } else { t.yellow };
        meters.push(elided_meter(t, &lbl, &val, (d.pct / 100.0) as f32, tone, half_w));
    }

    // 5. NET / WIFI
    let net_lbl = net_label(&m.net, ctx.privacy);
    let (net_val, net_frac, net_tone) = match m.net.signal {
        Some(dbm) => (
            format!("{dbm} dBm"),
            ((dbm as f32 + 90.0) / 60.0).clamp(0.0, 1.0),
            if dbm < -75 { t.yellow } else { t.green },
        ),
        None => {
            let up = !m.net.dev.is_empty();
            (if up { "up".into() } else { "—".into() }, if up { 1.0 } else { 0.0 }, t.green)
        }
    };
    meters.push(elided_meter(t, &net_lbl, &net_val, net_frac, net_tone, half_w));

    let mut body = column![].spacing(sp_sm).width(Length::Fill);
    let mut iter = meters.into_iter();
    while let Some(left) = iter.next() {
        let left_slot = container(left).width(Length::FillPortion(1));
        let right_slot: Element<'a, M> = match iter.next() {
            Some(right) => container(right).width(Length::FillPortion(1)).into(),
            None => space().width(Length::FillPortion(1)).into(),
        };
        body = body.push(row![left_slot, right_slot].spacing(sp_lg).width(Length::Fill));
    }

    // Footer line 1: WAN + LAN (masked under privacy)
    let wan_raw = if ctx.privacy {
        "—".to_owned()
    } else {
        m.external_ip
            .as_deref()
            .filter(|ip| !ip.is_empty())
            .unwrap_or("—")
            .to_owned()
    };
    let wan_col = if ctx.privacy || m.external_ip.as_deref().is_none_or(str::is_empty) {
        t.text_faint()
    } else {
        t.cyan
    };
    let mut addr_row = row![
        text(format!("WAN {}", elide_middle(&wan_raw, inner_w * 0.45, cap_px)))
            .font(MONO)
            .size(cap_px)
            .color(color(wan_col)),
    ]
    .spacing(sp_md)
    .align_y(Alignment::Center)
    .width(Length::Fill);
    if !ctx.privacy
        && let Some(lan) = m.net.addr.as_deref().filter(|a| !a.is_empty())
    {
        addr_row = addr_row.push(
            text(format!("LAN {}", elide_middle(lan, inner_w * 0.45, cap_px)))
                .font(MONO)
                .size(cap_px)
                .color(color(t.text_dim())),
        );
    }
    addr_row = addr_row.push(space::horizontal());
    body = body.push(addr_row);

    // Footer line 2: rx/tx rates · ping · optional battery
    let rates = format!("↓{} ↑{}", fmt_rate(m.net.rx_rate), fmt_rate(m.net.tx_rate));
    let (ping_str, ping_col) = if m.ping.ok {
        let ms = m.ping.ms.unwrap_or(0.0);
        let col = if ms > 80.0 { t.yellow } else { t.green };
        (format!("⇄ {:.0} ms", ms.round()), col)
    } else {
        ("⇄ timeout".to_owned(), t.red)
    };
    let mut scalar_row = row![
        text(rates).font(MONO_BOLD).size(cap_px).color(color(t.green)),
        text(ping_str).font(MONO_BOLD).size(cap_px).color(color(ping_col)),
        space::horizontal(),
    ]
    .spacing(sp_md)
    .align_y(Alignment::Center)
    .width(Length::Fill);
    if let Some(bat) = &m.battery {
        let low = bat.pct < 20.0 && !bat.charging && !bat.status.eq_ignore_ascii_case("charging");
        let bat_col = if low { t.red } else { t.text_dim() };
        scalar_row = scalar_row.push(
            text(format!("BAT {:.0}% {}", bat.pct.round(), bat.status.to_ascii_lowercase()))
                .font(MONO)
                .size(cap_px)
                .color(color(bat_col)),
        );
    }
    body = body.push(scalar_row);

    let hint = machine_hint(ctx.snapshot, ctx.privacy);
    card(t, "MACHINE", &hint, body.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_gpu_formatting_matches_screenshot() {
        let g0 = GpuRow {
            index: 0,
            name: "NVIDIA GeForce RTX 2070 SUPER".into(),
            util: 30.0,
            mem_used: 1_503_238_553,
            mem_total: 8 * 1024 * 1024 * 1024,
            temp: Some(42.0),
            holder: Some("lane-r970".into()),
            ..Default::default()
        };
        let (l0, v0, f0) = format_machine_gpu(&g0);
        assert_eq!(l0, "GPU0 2070 SUPER");
        assert_eq!(v0, "30% · 1.4G/8.0G · 42° · lane-r970");
        assert!((f0 - 0.175).abs() < 0.01);

        let g1 = GpuRow {
            index: 1,
            name: "NVIDIA GeForce RTX 2070".into(),
            util: 0.0,
            mem_used: 2 * 1024 * 1024,
            mem_total: 8 * 1024 * 1024 * 1024,
            temp: Some(32.0),
            holder: None,
            ..Default::default()
        };
        let (l1, v1, _) = format_machine_gpu(&g1);
        assert_eq!(l1, "GPU1 2070");
        assert_eq!(v1, "0% · 2.0M/8.0G · 32° · free");
    }

    #[test]
    fn machine_hint_and_wifi_respect_privacy() {
        let mut snap = Snapshot {
            user: Some("nathan".into()),
            host: Some("omarchy".into()),
            ..Default::default()
        };
        snap.machine.uptime = Some(2.0 * 86_400.0 + 19.0 * 3_600.0);
        assert_eq!(machine_hint(&snap, false), "nathan@omarchy · up 2d 19h");
        assert_eq!(machine_hint(&snap, true), "privacy · up 2d 19h");

        let wifi = NetStats {
            dev: "wlan0".into(),
            wireless: true,
            ssid: Some("HomeNet".into()),
            ..Default::default()
        };
        assert_eq!(net_label(&wifi, false), "WIFI HomeNet");
        assert_eq!(net_label(&wifi, true), "WIFI");

        let wired = NetStats { dev: "enp4s0".into(), wireless: false, ..Default::default() };
        assert_eq!(net_label(&wired, false), "NET enp4s0");
    }
}
