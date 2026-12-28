//! UPSTAIRS MACHINE card (Nathan's local customization): remote compute
//! telemetry in `~/.local/state/infomarchy/upstairs.json`, written by an
//! external poller. Read-only for Infomarchy. Unknown fields are kept in
//! `extra` so new poller fields never break parsing.

use serde::{Deserialize, Serialize};

use crate::serde_util::null_default;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpstairsState {
    pub online: bool,
    /// Tailscale address.
    pub ip: Option<String>,
    pub error: Option<String>,
    pub ping_ms: Option<f64>,
    /// `direct` / `relay`.
    pub link: Option<String>,
    pub ssh: Option<bool>,
    /// Epoch **seconds**.
    pub ts: Option<i64>,
    #[serde(deserialize_with = "null_default")]
    pub stats: UpstairsStats,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpstairsStats {
    /// Epoch seconds.
    pub ts: Option<i64>,
    #[serde(rename = "wslCpuPct")]
    pub wsl_cpu_pct: Option<f64>,
    #[serde(deserialize_with = "null_default")]
    pub load: Vec<f64>,
    pub threads: Option<u32>,
    /// `{threads: n|null}` when a CPU cap is set.
    #[serde(rename = "cpuCap")]
    pub cpu_cap: Option<CpuCap>,
    #[serde(rename = "wslMem")]
    pub wsl_mem: Option<MemPair>,
    pub disk: Option<MemPair>,
    /// Seconds.
    pub uptime: Option<f64>,
    #[serde(rename = "winCpuPct")]
    pub win_cpu_pct: Option<f64>,
    #[serde(rename = "winMem")]
    pub win_mem: Option<MemPair>,
    /// Running game executable (GAMING row).
    pub game: Option<String>,
    #[serde(rename = "gameCheckedAt")]
    pub game_checked_at: Option<i64>,
    pub temps: Option<UpstairsTemps>,
    /// `cool` / `warm` / `hot`.
    #[serde(rename = "tempGuard")]
    pub temp_guard: Option<String>,
    pub gpu: Option<UpstairsGpu>,
    /// `job-…` tmux sessions running upstairs.
    pub jobs: Option<Vec<String>>,
    /// Headless-lane jobs upstairs (`session → lane` rows).
    #[serde(rename = "jobStats")]
    pub job_stats: Option<Vec<JobStat>>,
    pub guard: Option<bool>,
    #[serde(rename = "guardState")]
    pub guard_state: Option<serde_json::Value>,
    pub paused: Option<bool>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuCap {
    /// `null` = unlimited.
    pub threads: Option<u32>,
    #[serde(rename = "quotaUs", skip_serializing_if = "Option::is_none")]
    pub quota_us: Option<i64>,
    #[serde(rename = "periodUs", skip_serializing_if = "Option::is_none")]
    pub period_us: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpstairsGpu {
    pub name: String,
    pub temp: Option<f64>,
    pub util: Option<f64>,
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
    /// `laneA + laneB` from the heavy-job registry.
    pub holder: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobStat {
    pub session: String,
    pub lane: String,
    pub cpu_pct: Option<f64>,
    pub rss: Option<u64>,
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
    pub total: u64,
    pub used: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpstairsTemps {
    pub ts: Option<String>,
    pub ok: bool,
    pub cpu_package_c: Option<f64>,
    pub cpu_core_max_c: Option<f64>,
    pub cpu_core_avg_c: Option<f64>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
