//! UPSTAIRS MACHINE (UI_SPEC §5.10, Nathan's): WIN CPU, WSL RAM, DISK /, GPU,
//! ONLINE link + latency + Tailscale IP, WIN RAM, GAMING/jobs/guard, CPU CAP,
//! CPU TEMP + temp guard. Stale after 20 s.

use iced::widget::{column, text};
use iced::Element;

use crate::common::ViewCtx;
use crate::widgets::card;

pub fn view<'a, M: 'a>(ctx: ViewCtx<'a>) -> Element<'a, M> {
    let up = ctx.snapshot.upstairs.as_ref();
    let hint = match up {
        Some(u) if u.online => "compute@upstairs".to_owned(),
        Some(_) => "offline".to_owned(),
        None => "no data".to_owned(),
    };
    card(ctx.theme, "UPSTAIRS MACHINE", &hint, column![text("")].into())
}

/// `CPU CAP 18/32 threads` / `CPU CAP unlimited` / `… unavailable` (headless-lanes.test.ts).
pub fn cpu_cap_line(stats: &infomarchy_core::upstairs::UpstairsStats) -> String {
    match (&stats.cpu_cap, stats.threads) {
        (Some(cap), Some(total)) if cap.threads.is_some() => format!("CPU CAP {}/{} threads", cap.threads.unwrap_or(0), total),
        (Some(cap), _) if cap.threads.is_none() => "CPU CAP unlimited".to_owned(),
        _ => "CPU CAP — (unavailable)".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::upstairs::{CpuCap, UpstairsStats};

    #[test]
    fn cpu_cap_text() {
        let s = UpstairsStats { threads: Some(32), cpu_cap: Some(CpuCap { threads: Some(18), ..Default::default() }), ..Default::default() };
        assert_eq!(cpu_cap_line(&s), "CPU CAP 18/32 threads");
        let s = UpstairsStats { cpu_cap: Some(CpuCap { threads: None, ..Default::default() }), ..Default::default() };
        assert_eq!(cpu_cap_line(&s), "CPU CAP unlimited");
        assert!(cpu_cap_line(&UpstairsStats::default()).contains("unavailable"));
    }
}
