//! UPSTAIRS MACHINE: read-only reader for `<state_dir>/upstairs.json`
//! (written by the external systemd `upstairs-stats` poller).
//! Stale after 20 s (`up = online && ssh && !stale`).

use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use infomarchy_core::UpstairsState;

use crate::context::CollectContext;

pub const STALE_AFTER_SECS: i64 = 20;
pub const MAX_UPSTAIRS_BYTES: u64 = 256 * 1024;

/// Read `<state_dir>/upstairs.json` safely (`O_NOFOLLOW | O_NONBLOCK`,
/// regular file only, 256 KiB cap). Never writes or modifies the file.
pub fn read_upstairs(ctx: &CollectContext) -> Option<UpstairsState> {
    read_upstairs_from(&ctx.state_dir.join("upstairs.json"))
}

/// Read an `upstairs.json` from an explicit path (testable).
pub fn read_upstairs_from(path: &Path) -> Option<UpstairsState> {
    let text = read_regular_nofollow(path, MAX_UPSTAIRS_BYTES)?;
    parse_upstairs(&text)
}

/// Parse `upstairs.json` contents leniently, preserving unknown keys in `extra`.
pub fn parse_upstairs(text: &str) -> Option<UpstairsState> {
    let mut val: serde_json::Value = serde_json::from_str(text).ok()?;
    if !val.is_object() {
        return None;
    }
    infomarchy_core::snapshot::strip_null_fields(&mut val);
    serde_json::from_value(val).ok()
}

/// True when `stats.ts` is absent or older than [`STALE_AFTER_SECS`] (20 s).
pub fn is_stale(state: &UpstairsState, now_ms: i64) -> bool {
    state.stats.ts.is_none_or(|t| now_ms / 1000 - t > STALE_AFTER_SECS)
}

/// True when `online && ssh && !stale`.
pub fn is_up(state: &UpstairsState, now_ms: i64) -> bool {
    state.online && state.ssh.unwrap_or(false) && !is_stale(state, now_ms)
}

/// Human-readable status hint matching `InfoView.qml`.
pub fn status_hint(state: &UpstairsState, now_ms: i64) -> String {
    if state.ts.is_none() {
        return "no data".into();
    }
    if is_up(state, now_ms) {
        let up = format_uptime(state.stats.uptime.unwrap_or(0.0));
        return format!("compute@upstairs · up {up}");
    }
    if let Some(err) = state.error.as_deref().filter(|e| !e.is_empty()) {
        return err.to_owned();
    }
    if is_stale(state, now_ms) {
        "stale".into()
    } else {
        "offline".into()
    }
}

/// Format the CPU CAP label (`CPU CAP 18/32 threads`, `CPU CAP unlimited`, or unavailable).
pub fn cpu_cap_label(state: &UpstairsState) -> String {
    match &state.stats.cpu_cap {
        Some(cap) => match cap.threads {
            None => "CPU CAP unlimited".into(),
            Some(capped) => match state.stats.threads {
                Some(total) if total > 0 => format!("CPU CAP {capped}/{total} threads"),
                _ => format!("CPU CAP {capped} threads"),
            },
        },
        None => "CPU CAP — (unavailable)".into(),
    }
}

/// Format the CPU TEMP label (`CPU TEMP 88°C · temp guard cool`, or unavailable).
pub fn cpu_temp_label(state: &UpstairsState) -> String {
    let guard = state.stats.temp_guard.as_deref().filter(|s| !s.is_empty()).unwrap_or("unknown");
    match &state.stats.temps {
        Some(t) if t.ok => match t.cpu_package_c {
            Some(c) if c.is_finite() => format!("CPU TEMP {:.0}°C · temp guard {guard}", c),
            _ => format!("CPU TEMP — (unavailable) · temp guard {guard}"),
        },
        _ => format!("CPU TEMP — (unavailable) · temp guard {guard}"),
    }
}

/// Format gaming status line (`GAME UNKNOWN`, `GAMING · <game>`, `FREE · no game`).
pub fn game_label(state: &UpstairsState) -> String {
    match state.stats.game.as_deref() {
        None => "GAME UNKNOWN".into(),
        Some("") => "FREE · no game".into(),
        Some(g) => format!("GAMING · {g}"),
    }
}

fn format_uptime(secs: f64) -> String {
    let total = secs.max(0.0) as u64;
    let days = total / 86_400;
    let hours = (total % 86_400) / 3600;
    let mins = (total % 3600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

fn read_regular_nofollow(path: &Path, limit: u64) -> Option<String> {
    let flags = nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits();
    let file = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut buf = Vec::with_capacity(meta.len().min(limit) as usize);
    file.take(limit + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > limit {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "ts": 1798493800,
      "online": true,
      "ip": "100.64.0.42",
      "error": null,
      "pingMs": 1.8,
      "link": "direct",
      "ssh": true,
      "stats": {
        "ts": 1798493795,
        "wslCpuPct": 42.5,
        "load": [3.2, 2.8, 2.1],
        "threads": 32,
        "cpuCap": { "quotaUs": 1800000, "periodUs": 100000, "threads": 18 },
        "wslMem": { "total": 68719476736, "used": 21474836480 },
        "disk": { "total": 2000000000000, "used": 800000000000 },
        "uptime": 7500,
        "winCpuPct": 19.3,
        "winMem": { "total": 137438953472, "used": 45000000000 },
        "gpu": {
          "name": "NVIDIA RTX 4090",
          "temp": 63,
          "util": 88,
          "memUsed": 16000000000,
          "memTotal": 25769803776,
          "holder": "r31_gpu + sweep"
        },
        "game": "",
        "gameCheckedAt": 1798493790,
        "temps": { "ts": "2026-12-28T22:00:00Z", "ok": true, "cpu_package_c": 88, "cpu_core_max_c": 91 },
        "tempGuard": "cool",
        "jobs": ["job-heavy-recon_z-up-4"],
        "jobStats": [{ "session": "job-heavy-recon_z-up-4", "lane": "z", "cpuPct": 410.5, "rss": 4294967296, "proc": 12 }],
        "guard": true,
        "paused": false,
        "futureField": "preserved"
      }
    }"#;

    #[test]
    fn parses_all_fields_and_preserves_extra() {
        let u = parse_upstairs(SAMPLE).expect("valid upstairs json");
        assert!(u.online);
        assert_eq!(u.ip.as_deref(), Some("100.64.0.42"));
        assert_eq!(u.ping_ms, Some(1.8));
        assert_eq!(u.link.as_deref(), Some("direct"));
        assert_eq!(u.ssh, Some(true));
        assert_eq!(u.stats.win_cpu_pct, Some(19.3));
        assert_eq!(u.stats.wsl_cpu_pct, Some(42.5));
        assert_eq!(u.stats.win_mem.unwrap().total, 137_438_953_472);
        assert_eq!(u.stats.wsl_mem.unwrap().used, 21_474_836_480);
        assert_eq!(u.stats.disk.unwrap().used, 800_000_000_000);
        let gpu = u.stats.gpu.as_ref().unwrap();
        assert_eq!(gpu.name, "NVIDIA RTX 4090");
        assert_eq!(gpu.holder.as_deref(), Some("r31_gpu + sweep"));
        let jobs = u.stats.job_stats.as_ref().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].lane, "z");
        assert_eq!(u.stats.extra.get("futureField").and_then(|v| v.as_str()), Some("preserved"));
    }

    #[test]
    fn staleness_and_up_boundary_20s() {
        let u = parse_upstairs(SAMPLE).unwrap();
        // stats.ts = 1798493795
        // exactly 20s later -> NOT stale
        let at_20s = (1_798_493_795 + 20) * 1000;
        assert!(!is_stale(&u, at_20s));
        assert!(is_up(&u, at_20s));
        assert!(u.is_up(at_20s));
        assert_eq!(status_hint(&u, at_20s), "compute@upstairs · up 2h 5m");

        // 21s later -> stale -> NOT up
        let at_21s = (1_798_493_795 + 21) * 1000;
        assert!(is_stale(&u, at_21s));
        assert!(!is_up(&u, at_21s));
        assert!(!u.is_up(at_21s));
        assert_eq!(status_hint(&u, at_21s), "stale");

        // ssh false -> not up even when fresh
        let mut no_ssh = u.clone();
        no_ssh.ssh = Some(false);
        assert!(!is_up(&no_ssh, at_20s));
        assert_eq!(status_hint(&no_ssh, at_20s), "offline");

        // online false -> not up
        let mut offline = u.clone();
        offline.online = false;
        offline.error = Some("offline".into());
        assert!(!is_up(&offline, at_20s));
        assert_eq!(status_hint(&offline, at_20s), "offline");
    }

    #[test]
    fn cpu_cap_temp_and_game_labels_match_spec() {
        let mut u = parse_upstairs(SAMPLE).unwrap();
        assert_eq!(cpu_cap_label(&u), "CPU CAP 18/32 threads");
        assert_eq!(cpu_temp_label(&u), "CPU TEMP 88°C · temp guard cool");
        assert_eq!(game_label(&u), "FREE · no game");

        u.stats.cpu_cap.as_mut().unwrap().threads = None;
        assert_eq!(cpu_cap_label(&u), "CPU CAP unlimited");

        u.stats.cpu_cap = None;
        assert!(cpu_cap_label(&u).contains("unavailable"));

        u.stats.temps = None;
        assert!(cpu_temp_label(&u).contains("— (unavailable)"));

        u.stats.game = Some("Cyberpunk2077.exe".into());
        assert_eq!(game_label(&u), "GAMING · Cyberpunk2077.exe");

        u.stats.game = None;
        assert_eq!(game_label(&u), "GAME UNKNOWN");
    }

    #[test]
    fn refuses_symlinks_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.json");
        std::fs::write(&target, SAMPLE).unwrap();
        let link = dir.path().join("upstairs.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_upstairs_from(&link).is_none());
        assert!(read_upstairs_from(&target).is_some());

        let huge = dir.path().join("huge.json");
        std::fs::write(&huge, " ".repeat((MAX_UPSTAIRS_BYTES + 10) as usize)).unwrap();
        assert!(read_upstairs_from(&huge).is_none());
    }
}
