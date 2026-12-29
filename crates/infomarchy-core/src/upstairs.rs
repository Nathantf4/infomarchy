//! UPSTAIRS MACHINE card (Nathan's local customization): remote compute
//! telemetry in `~/.local/state/infomarchy/upstairs.json`, written by an
//! external poller. Read-only for Infomarchy.
//!
//! Parsing is deliberately resilient: JSON floats for integer counts (such as
//! `cpuCap.threads: 32.0`), `null`s, unknown keys (`extra`), or a single
//! malformed optional sub-object never reject the whole `upstairs.json` file.

use serde::{Deserialize, Serialize};

use crate::serde_util::{
    lenient_bool, lenient_default, lenient_opt, lenient_opt_obj, lenient_string, lenient_u64,
    lenient_vec_f64, opt_bool, opt_f64, opt_i64, opt_string, opt_u32, opt_u64,
};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpstairsState {
    #[serde(deserialize_with = "lenient_bool")]
    pub online: bool,
    /// Tailscale address.
    #[serde(deserialize_with = "opt_string")]
    pub ip: Option<String>,
    #[serde(deserialize_with = "opt_string")]
    pub error: Option<String>,
    #[serde(deserialize_with = "opt_f64")]
    pub ping_ms: Option<f64>,
    /// `direct` / `relay`.
    #[serde(deserialize_with = "opt_string")]
    pub link: Option<String>,
    #[serde(deserialize_with = "opt_bool")]
    pub ssh: Option<bool>,
    /// Epoch **seconds**.
    #[serde(deserialize_with = "opt_i64")]
    pub ts: Option<i64>,
    #[serde(deserialize_with = "lenient_default")]
    pub stats: UpstairsStats,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpstairsStats {
    /// Epoch seconds.
    #[serde(deserialize_with = "opt_i64")]
    pub ts: Option<i64>,
    #[serde(rename = "wslCpuPct", deserialize_with = "opt_f64")]
    pub wsl_cpu_pct: Option<f64>,
    #[serde(deserialize_with = "lenient_vec_f64")]
    pub load: Vec<f64>,
    #[serde(deserialize_with = "opt_u32")]
    pub threads: Option<u32>,
    /// `{threads: n|null}` when a CPU cap is set.
    #[serde(rename = "cpuCap", deserialize_with = "lenient_opt_obj")]
    pub cpu_cap: Option<CpuCap>,
    #[serde(rename = "wslMem", deserialize_with = "lenient_opt_obj")]
    pub wsl_mem: Option<MemPair>,
    #[serde(deserialize_with = "lenient_opt_obj")]
    pub disk: Option<MemPair>,
    /// Seconds.
    #[serde(deserialize_with = "opt_f64")]
    pub uptime: Option<f64>,
    #[serde(rename = "winCpuPct", deserialize_with = "opt_f64")]
    pub win_cpu_pct: Option<f64>,
    #[serde(rename = "winMem", deserialize_with = "lenient_opt_obj")]
    pub win_mem: Option<MemPair>,
    /// Running game executable (GAMING row).
    #[serde(deserialize_with = "opt_string")]
    pub game: Option<String>,
    #[serde(rename = "gameCheckedAt", deserialize_with = "opt_i64")]
    pub game_checked_at: Option<i64>,
    #[serde(deserialize_with = "lenient_opt_obj")]
    pub temps: Option<UpstairsTemps>,
    /// `cool` / `warm` / `hot`.
    #[serde(rename = "tempGuard", deserialize_with = "opt_string")]
    pub temp_guard: Option<String>,
    #[serde(deserialize_with = "lenient_opt_obj")]
    pub gpu: Option<UpstairsGpu>,
    /// `job-…` tmux sessions running upstairs.
    #[serde(deserialize_with = "lenient_opt")]
    pub jobs: Option<Vec<String>>,
    /// Headless-lane jobs upstairs (`session → lane` rows).
    #[serde(rename = "jobStats", deserialize_with = "lenient_opt")]
    pub job_stats: Option<Vec<JobStat>>,
    #[serde(deserialize_with = "opt_bool")]
    pub guard: Option<bool>,
    #[serde(rename = "guardState")]
    pub guard_state: Option<serde_json::Value>,
    #[serde(deserialize_with = "opt_bool")]
    pub paused: Option<bool>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuCap {
    /// `null` = unlimited. Accepts integer or float (e.g. `32.0` from Python poller).
    #[serde(deserialize_with = "opt_u32")]
    pub threads: Option<u32>,
    #[serde(rename = "quotaUs", skip_serializing_if = "Option::is_none", deserialize_with = "opt_i64")]
    pub quota_us: Option<i64>,
    #[serde(rename = "periodUs", skip_serializing_if = "Option::is_none", deserialize_with = "opt_i64")]
    pub period_us: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpstairsGpu {
    #[serde(deserialize_with = "lenient_string")]
    pub name: String,
    #[serde(deserialize_with = "opt_f64")]
    pub temp: Option<f64>,
    #[serde(deserialize_with = "opt_f64")]
    pub util: Option<f64>,
    #[serde(deserialize_with = "opt_u64")]
    pub mem_used: Option<u64>,
    #[serde(deserialize_with = "opt_u64")]
    pub mem_total: Option<u64>,
    /// `laneA + laneB` from the heavy-job registry.
    #[serde(deserialize_with = "opt_string")]
    pub holder: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobStat {
    #[serde(deserialize_with = "lenient_string")]
    pub session: String,
    #[serde(deserialize_with = "lenient_string")]
    pub lane: String,
    #[serde(deserialize_with = "opt_f64")]
    pub cpu_pct: Option<f64>,
    #[serde(deserialize_with = "opt_u64")]
    pub rss: Option<u64>,
    #[serde(deserialize_with = "opt_u32")]
    pub proc: Option<u32>,
}

impl UpstairsState {
    /// `stale = !stats.ts || now_s - stats.ts > 20`.
    pub fn is_stale(&self, now_ms: i64) -> bool {
        self.stats.ts.is_none_or(|t| now_ms / 1000 - t > 20)
    }
    /// `up = online && ssh && !stale`.
    pub fn is_up(&self, now_ms: i64) -> bool {
        self.online && self.ssh.unwrap_or(false) && !self.is_stale(now_ms)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemPair {
    #[serde(deserialize_with = "lenient_u64")]
    pub total: u64,
    #[serde(deserialize_with = "lenient_u64")]
    pub used: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpstairsTemps {
    #[serde(deserialize_with = "opt_string")]
    pub ts: Option<String>,
    #[serde(deserialize_with = "lenient_bool")]
    pub ok: bool,
    #[serde(deserialize_with = "opt_f64")]
    pub cpu_package_c: Option<f64>,
    #[serde(deserialize_with = "opt_f64")]
    pub cpu_core_max_c: Option<f64>,
    #[serde(deserialize_with = "opt_f64")]
    pub cpu_core_avg_c: Option<f64>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_live_float_cpu_cap_threads_and_all_fields() {
        let json = r#"{
            "online": true,
            "ip": "100.64.0.1",
            "error": null,
            "pingMs": 1.0,
            "link": "direct",
            "ssh": true,
            "ts": 1798505273,
            "stats": {
                "ts": 1798505272,
                "wslCpuPct": 0.1,
                "load": [0.24, 0.25, 0.18],
                "threads": 32.0,
                "cpuCap": {"quotaUs": 3200000.0, "periodUs": 100000, "threads": 32.0},
                "wslMem": {"total": 42057498624.0, "used": 603947008},
                "disk": {"total": 1081101176832, "used": 740614287360},
                "uptime": 13499,
                "winCpuPct": 8.0,
                "winMem": {"total": 68461400064, "used": 17883467776},
                "game": "",
                "gameCheckedAt": 1798505261,
                "temps": {"ts": "2026-12-29T00:47:52Z", "ok": true, "cpu_package_c": 51.0},
                "tempGuard": "cool",
                "jobs": [],
                "jobStats": [{"session": "job-1", "lane": "r970", "cpuPct": 45.2, "rss": 1048576.0, "proc": 4.0}],
                "guard": true,
                "paused": false
            }
        }"#;
        let state: UpstairsState = serde_json::from_str(json).expect("live upstairs shape must parse");
        assert!(state.online);
        assert_eq!(state.ssh, Some(true));
        assert_eq!(state.stats.threads, Some(32));
        let cap = state.stats.cpu_cap.as_ref().expect("cpuCap parsed");
        assert_eq!(cap.threads, Some(32));
        assert_eq!(cap.quota_us, Some(3_200_000));
        assert_eq!(cap.period_us, Some(100_000));
        assert_eq!(state.stats.game.as_deref(), Some(""));
        assert_eq!(state.stats.temps.as_ref().and_then(|t| t.cpu_package_c), Some(51.0));
        assert_eq!(state.stats.job_stats.as_ref().unwrap()[0].proc, Some(4));
        assert_eq!(state.stats.job_stats.as_ref().unwrap()[0].rss, Some(1_048_576));
    }

    #[test]
    fn malformed_optional_subobjects_do_not_blank_whole_upstairs_state() {
        let json = r#"{
            "online": true,
            "ssh": true,
            "ts": 1798505273,
            "stats": {
                "ts": 1798505272,
                "threads": 32,
                "cpuCap": "unexpected-string",
                "temps": 12345,
                "gpu": ["bad"],
                "jobStats": {"not": "array"},
                "wslMem": {"total": "bad", "used": null},
                "tempGuard": "cool"
            }
        }"#;
        let state: UpstairsState = serde_json::from_str(json).expect("malformed subobjects degrade cleanly");
        assert!(state.online);
        assert!(state.is_up(1_798_505_280_000));
        assert_eq!(state.stats.threads, Some(32));
        assert!(state.stats.cpu_cap.is_none());
        assert!(state.stats.temps.is_none());
        assert!(state.stats.gpu.is_none());
        assert!(state.stats.job_stats.is_none());
        assert_eq!(state.stats.temp_guard.as_deref(), Some("cool"));
    }
}
