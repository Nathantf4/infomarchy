//! UPSTAIRS MACHINE (UI_SPEC §5.10, Nathan's): remote compute telemetry from
//! `upstairs.json`: WIN CPU, WSL RAM, DISK /, GPU, ONLINE/STALE/OFFLINE status,
//! direct/relay latency, Tailscale IP (masked in privacy), WIN RAM,
//! GAMING/FREE, jobs, guard, wsl%, CPU CAP, CPU TEMP, temp guard, and
//! active job-lane rows. Stale after 20 s.

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length};
use infomarchy_core::theme::{font, spacing};
use infomarchy_core::upstairs::{MemPair, UpstairsState, UpstairsStats};

use crate::charts::{
    elided_meter, fmt_bytes, fmt_dur, fmt_pct, short_gpu_name, temp_text,
};
use crate::common::{color, ViewCtx};
use crate::widgets::{card, elide_middle, MONO, MONO_BOLD};

fn mem_frac(up: bool, pair: Option<MemPair>) -> f32 {
    if !up {
        return 0.0;
    }
    match pair {
        Some(p) if p.total > 0 => (p.used as f64 / p.total as f64).clamp(0.0, 1.0) as f32,
        _ => 0.0,
    }
}

/// `CPU CAP 18/32 threads` / `CPU CAP unlimited` / `CPU CAP — (unavailable)` (`headless-lanes.test.ts`).
pub fn cpu_cap_line(stats: &UpstairsStats) -> String {
    match (&stats.cpu_cap, stats.threads) {
        (Some(cap), Some(total)) if cap.threads.is_some() => {
            format!("CPU CAP {}/{} threads", cap.threads.unwrap_or(0), total)
        }
        (Some(cap), _) if cap.threads.is_none() => "CPU CAP unlimited".to_owned(),
        _ => "CPU CAP — (unavailable)".to_owned(),
    }
}

/// Offline-aware CPU CAP line.
pub fn cpu_cap_line_for(up: bool, stats: &UpstairsStats) -> String {
    if !up {
        return "CPU CAP — (unavailable)".to_owned();
    }
    cpu_cap_line(stats)
}

/// `CPU TEMP 70°C · temp guard cool` / `CPU TEMP — (unavailable) · temp guard unknown`.
pub fn cpu_temp_line(up: bool, stats: &UpstairsStats) -> String {
    let temp = if up
        && let Some(temps) = &stats.temps
        && temps.ok
        && let Some(c) = temps.cpu_package_c
        && c.is_finite()
    {
        format!("{:.0}°C", c.round())
    } else {
        "— (unavailable)".to_owned()
    };
    let guard = stats
        .temp_guard
        .as_deref()
        .filter(|g| !g.is_empty())
        .unwrap_or("unknown");
    format!("CPU TEMP {temp} · temp guard {guard}")
}

/// Card hint for UPSTAIRS MACHINE (`compute@upstairs · up Xm`, error, `stale`, `offline`, `no data`).
pub fn upstairs_hint(u: Option<&UpstairsState>, now_ms: i64) -> String {
    let Some(u) = u else {
        return "no data".to_owned();
    };
    if u.ts.is_none() {
        return "no data".to_owned();
    }
    let stale = u.is_stale(now_ms);
    if u.is_up(now_ms) {
        return format!("compute@upstairs · up {}", fmt_dur(u.stats.uptime.unwrap_or(0.0)));
    }
    if let Some(err) = u.error.as_deref().filter(|e| !e.is_empty()) {
        return err.to_owned();
    }
    if stale {
        "stale".to_owned()
    } else {
        "offline".to_owned()
    }
}

/// Format gaming status badge (`GAMING · <exe>` / `FREE · no game` / `GAME UNKNOWN`).
pub fn game_status_label(stats: &UpstairsStats) -> (String, bool) {
    match stats.game.as_deref() {
        Some(g) if !g.is_empty() => (format!("GAMING · {g}"), true),
        Some(_) => ("FREE · no game".to_owned(), false),
        None => ("GAME UNKNOWN".to_owned(), false),
    }
}

pub fn view<'a, M: 'a>(ctx: ViewCtx<'a>) -> Element<'a, M> {
    let t = ctx.theme;
    let cap_px = ctx.px(font::CAPTION);
    let sp_sm = ctx.sp(spacing::SM);
    let sp_md = ctx.sp(spacing::MD);
    let sp_lg = ctx.sp(spacing::LG);
    let inner_w = (ctx.width - ctx.sp(spacing::XL) * 2.0).max(240.0);
    let half_w = ((inner_w - sp_lg) / 2.0).max(100.0);

    let up_opt = ctx.snapshot.upstairs.as_ref();
    let default_state = UpstairsState::default();
    let u = up_opt.unwrap_or(&default_state);
    let s = &u.stats;
    let stale = up_opt.is_none_or(|st| st.is_stale(ctx.now_ms));
    let up = up_opt.is_some_and(|st| st.is_up(ctx.now_ms));
    let hint = upstairs_hint(up_opt, ctx.now_ms);

    // ---- 2x2 Meter grid: WIN CPU, WSL RAM, DISK /, GPU ----
    let win_cpu_val = if up {
        let load0 = s.load.first().copied().unwrap_or(0.0);
        format!(
            "{} · {load0:.2} · {}t",
            fmt_pct(s.win_cpu_pct),
            s.threads.unwrap_or(0)
        )
    } else {
        "—".to_owned()
    };
    let win_cpu_frac = if up {
        (s.win_cpu_pct.unwrap_or(0.0) / 100.0) as f32
    } else {
        0.0
    };
    let win_cpu_tone = if s.win_cpu_pct.unwrap_or(0.0) > 85.0 {
        t.red
    } else {
        t.blue
    };

    let wsl_frac = mem_frac(up, s.wsl_mem);
    let wsl_val = match (up, s.wsl_mem) {
        (true, Some(wm)) if wm.total > 0 => format!(
            "{}/{} · {}",
            fmt_bytes(wm.used),
            fmt_bytes(wm.total),
            fmt_pct(Some(100.0 * wsl_frac as f64))
        ),
        _ => "—".to_owned(),
    };
    let wsl_tone = if wsl_frac > 0.9 { t.red } else { t.green };

    let disk_frac = mem_frac(up, s.disk);
    let disk_val = match (up, s.disk) {
        (true, Some(dk)) if dk.total > 0 => format!(
            "{}/{} · {}",
            fmt_bytes(dk.used),
            fmt_bytes(dk.total),
            fmt_pct(Some(100.0 * disk_frac as f64))
        ),
        _ => "—".to_owned(),
    };
    let disk_tone = if disk_frac > 0.9 { t.red } else { t.yellow };

    let (gpu_lbl, gpu_val, gpu_frac, gpu_tone) = match &s.gpu {
        Some(g) => {
            let short = short_gpu_name(&g.name, false);
            let lbl = if short.is_empty() {
                "GPU".to_owned()
            } else {
                format!("GPU {short}")
            };
            let val = if up {
                let holder = if s.game.as_deref().is_some_and(|x| !x.is_empty()) {
                    "his game"
                } else {
                    g.holder
                        .as_deref()
                        .filter(|h| !h.is_empty())
                        .unwrap_or("free")
                };
                format!(
                    "{:.0}% · {}/{} · {} · {holder}",
                    g.util.unwrap_or(0.0).round(),
                    fmt_bytes(g.mem_used.unwrap_or(0)),
                    fmt_bytes(g.mem_total.unwrap_or(0)),
                    temp_text(g.temp),
                )
            } else {
                "—".to_owned()
            };
            let frac = if up {
                (g.util.unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            let tone = if g.temp.is_some_and(|c| c > 80.0) {
                t.red
            } else {
                t.magenta
            };
            (lbl, val, frac, tone)
        }
        None => ("GPU".to_owned(), "—".to_owned(), 0.0, t.magenta),
    };

    let row1 = row![
        container(elided_meter(t, "WIN CPU", &win_cpu_val, win_cpu_frac, win_cpu_tone, half_w))
            .width(Length::FillPortion(1)),
        container(elided_meter(t, "WSL RAM", &wsl_val, wsl_frac, wsl_tone, half_w))
            .width(Length::FillPortion(1)),
    ]
    .spacing(sp_lg)
    .width(Length::Fill);

    let row2 = row![
        container(elided_meter(t, "DISK /", &disk_val, disk_frac, disk_tone, half_w))
            .width(Length::FillPortion(1)),
        container(elided_meter(t, &gpu_lbl, &gpu_val, gpu_frac, gpu_tone, half_w))
            .width(Length::FillPortion(1)),
    ]
    .spacing(sp_lg)
    .width(Length::Fill);

    // ---- Status line 1: ● ONLINE/STALE/OFFLINE · link ⇄ ms · TS ip ... WIN RAM ----
    let (badge_txt, badge_col) = if up {
        ("● ONLINE", t.green)
    } else if u.online && stale {
        ("● STALE", t.red)
    } else {
        ("● OFFLINE", t.red)
    };
    let mut line1 = row![
        text(badge_txt).font(MONO_BOLD).size(cap_px).color(color(badge_col)),
    ]
    .spacing(sp_md)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    if up
        && let Some(ping) = u.ping_ms
    {
        let link = u.link.as_deref().unwrap_or("");
        let link_col = if link == "direct" { t.green } else { t.yellow };
        line1 = line1.push(
            text(format!("{link} ⇄ {:.0} ms", ping.round()))
                .font(MONO)
                .size(cap_px)
                .color(color(link_col)),
        );
    }
    if !ctx.privacy
        && let Some(ip) = u.ip.as_deref().filter(|i| !i.is_empty())
    {
        line1 = line1.push(
            text(format!("TS {ip}"))
                .font(MONO)
                .size(cap_px)
                .color(color(t.text_dim())),
        );
    }
    line1 = line1.push(space::horizontal());
    if up
        && let Some(wn) = s.win_mem
        && wn.total > 0
    {
        let frac = mem_frac(true, Some(wn));
        line1 = line1.push(
            text(format!(
                "WIN RAM {}/{} · {}",
                fmt_bytes(wn.used),
                fmt_bytes(wn.total),
                fmt_pct(Some(100.0 * frac as f64))
            ))
            .font(MONO)
            .size(cap_px)
            .color(color(t.text_dim())),
        );
    }

    let mut body = column![row1, row2, line1].spacing(sp_sm).width(Length::Fill);

    // ---- Status line 2 (when up): GAMING/FREE · jobs · guard ... wsl N% ----
    if up {
        let (game_txt, is_gaming) = game_status_label(s);
        let game_col = if is_gaming { t.red } else { t.green };
        let jobs_n = s.jobs.as_ref().map_or(0, Vec::len);
        let paused = s.paused.unwrap_or(false);
        let jobs_txt = if paused {
            format!("jobs {jobs_n} · PAUSED")
        } else {
            format!("jobs {jobs_n}")
        };
        let jobs_col = if paused { t.yellow } else { t.cyan };

        let guard_on = s.guard.unwrap_or(false);
        let guard_blind = s
            .extra
            .get("guardBlind")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let guard_txt = format!(
            "guard {}{}",
            if guard_on { "on" } else { "off" },
            if guard_blind { " · tasklist failing" } else { "" }
        );
        let guard_col = if guard_on { t.text_dim() } else { t.yellow };

        let line2 = row![
            text(game_txt).font(MONO_BOLD).size(cap_px).color(color(game_col)),
            text(jobs_txt).font(MONO).size(cap_px).color(color(jobs_col)),
            text(guard_txt).font(MONO).size(cap_px).color(color(guard_col)),
            space::horizontal(),
            text(format!("wsl {}", fmt_pct(s.wsl_cpu_pct)))
                .font(MONO)
                .size(cap_px)
                .color(color(t.text_dim())),
        ]
        .spacing(sp_md)
        .align_y(Alignment::Center)
        .width(Length::Fill);
        body = body.push(line2);
    }

    // ---- CPU CAP + CPU TEMP lines ----
    body = body.push(
        text(cpu_cap_line_for(up, s))
            .font(MONO)
            .size(cap_px)
            .color(color(t.text_dim())),
    );
    body = body.push(
        text(cpu_temp_line(up, s))
            .font(MONO)
            .size(cap_px)
            .color(color(t.text_dim())),
    );

    // ---- Active job-lane rows ----
    if up
        && let Some(jobs) = &s.job_stats
    {
        for j in jobs {
            let line = format!(
                "{} → {} · cpu {} · rss {} · {} proc",
                j.session,
                j.lane,
                fmt_pct(j.cpu_pct),
                fmt_bytes(j.rss.unwrap_or(0)),
                j.proc.unwrap_or(0),
            );
            body = body.push(
                text(elide_middle(&line, inner_w, cap_px))
                    .font(MONO)
                    .size(cap_px)
                    .color(color(t.text_dim())),
            );
        }
    }

    card(t, "UPSTAIRS MACHINE", &hint, body.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::upstairs::{CpuCap, UpstairsTemps};

    #[test]
    fn cpu_cap_and_temp_lines_match_headless_lanes_tests() {
        let s = UpstairsStats {
            threads: Some(32),
            cpu_cap: Some(CpuCap { threads: Some(18), ..Default::default() }),
            temps: Some(UpstairsTemps {
                ok: true,
                cpu_package_c: Some(88.0),
                ..Default::default()
            }),
            temp_guard: Some("cool".into()),
            ..Default::default()
        };
        assert_eq!(cpu_cap_line(&s), "CPU CAP 18/32 threads");
        assert_eq!(cpu_temp_line(true, &s), "CPU TEMP 88°C · temp guard cool");

        let unlim = UpstairsStats {
            cpu_cap: Some(CpuCap { threads: None, ..Default::default() }),
            ..Default::default()
        };
        assert_eq!(cpu_cap_line(&unlim), "CPU CAP unlimited");
        assert!(cpu_cap_line(&UpstairsStats::default()).contains("unavailable"));
        assert!(cpu_temp_line(true, &UpstairsStats::default()).contains("— (unavailable)"));
        assert_eq!(cpu_cap_line_for(false, &s), "CPU CAP — (unavailable)");
    }

    #[test]
    fn stale_after_20s_and_hint_states() {
        let now_ms = 1_700_000_050_000;
        let fresh = UpstairsState {
            online: true,
            ssh: Some(true),
            ts: Some(1_700_000_040),
            stats: UpstairsStats {
                ts: Some(1_700_000_040), // 10s ago
                uptime: Some(35.0 * 60.0),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(fresh.is_up(now_ms));
        assert_eq!(upstairs_hint(Some(&fresh), now_ms), "compute@upstairs · up 35m");

        let stale = UpstairsState {
            online: true,
            ssh: Some(true),
            ts: Some(1_700_000_000),
            stats: UpstairsStats { ts: Some(1_700_000_000), ..Default::default() }, // 50s ago
            ..Default::default()
        };
        assert!(stale.is_stale(now_ms));
        assert!(!stale.is_up(now_ms));
        assert_eq!(upstairs_hint(Some(&stale), now_ms), "stale");
        assert_eq!(upstairs_hint(None, now_ms), "no data");
    }

    #[test]
    fn game_status_distinguishes_gaming_free_and_unknown() {
        let gaming = UpstairsStats { game: Some("EscapeFromTarkov_BE.exe".into()), ..Default::default() };
        assert_eq!(game_status_label(&gaming), ("GAMING · EscapeFromTarkov_BE.exe".into(), true));

        let free = UpstairsStats { game: Some(String::new()), ..Default::default() };
        assert_eq!(game_status_label(&free), ("FREE · no game".into(), false));

        let unknown = UpstairsStats { game: None, ..Default::default() };
        assert_eq!(game_status_label(&unknown), ("GAME UNKNOWN".into(), false));
    }
}
