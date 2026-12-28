//! `snapshot.machine` — MACHINE card, PROCESSES · BTOP + NVTOP panel.

use serde::{Deserialize, Serialize};

use crate::serde_util::null_default;
use crate::EpochMs;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MachineStats {
    #[serde(deserialize_with = "null_default")]
    pub cpu: CpuStats,
    #[serde(deserialize_with = "null_default")]
    pub mem: MemStats,
    /// Mounted filesystems (`/`, `/home`, ...), btrfs duplicates deduped by (size, used).
    #[serde(deserialize_with = "null_default")]
    pub disks: Vec<DiskStats>,
    #[serde(deserialize_with = "null_default")]
    pub net: NetStats,
    #[serde(deserialize_with = "null_default")]
    pub ping: PingStats,
    pub battery: Option<Battery>,
    /// First GPU (legacy single-GPU field).
    pub gpu: Option<GpuSummary>,
    /// All GPUs (`nvidia-smi` rows) — dual-GPU MACHINE card + NVTOP rows.
    #[serde(deserialize_with = "null_default")]
    pub gpus: Vec<GpuRow>,
    /// CPU package temperature, °C.
    pub temp: Option<f64>,
    /// Uptime seconds.
    pub uptime: Option<f64>,
    /// WAN address (cached 15 min).
    pub external_ip: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub procs: ProcsStats,
    /// NVTOP process table.
    #[serde(deserialize_with = "null_default")]
    pub gpu_procs: Vec<GpuProc>,
    #[serde(deserialize_with = "null_default")]
    pub cpu_detail: CpuDetail,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CpuStats {
    /// `null` on the first tick (no baseline yet).
    pub pct: Option<f64>,
    /// 1/5/15-minute load averages (sometimes longer in demo data).
    #[serde(deserialize_with = "null_default")]
    pub load: Vec<f64>,
    pub cores: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MemStats {
    pub total: u64,
    pub used: u64,
    pub pct: f64,
    pub swap_total: u64,
    pub swap_used: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DiskStats {
    pub mount: String,
    pub size: u64,
    pub used: u64,
    pub avail: u64,
    pub pct: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetStats {
    pub dev: String,
    pub wireless: bool,
    pub ssid: Option<String>,
    /// dBm.
    pub signal: Option<i32>,
    pub freq: Option<f64>,
    pub bitrate: Option<f64>,
    /// LAN address.
    pub addr: Option<String>,
    pub rx: u64,
    pub tx: u64,
    /// Bytes/s since the previous tick.
    pub rx_rate: f64,
    pub tx_rate: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PingStats {
    pub host: String,
    pub label: String,
    pub ms: Option<f64>,
    pub ok: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Battery {
    /// power_supply dir name (`BAT0`).
    pub name: String,
    pub pct: f64,
    pub status: String,
    pub charging: bool,
    /// Watts, when reported.
    pub power: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GpuSummary {
    pub name: String,
    pub util: f64,
    pub mem_used: u64,
    pub mem_total: u64,
    pub temp: Option<f64>,
}

/// One `nvidia-smi --query-gpu` row (`GpuRow` in collector.ts).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GpuRow {
    pub index: u32,
    pub uuid: String,
    pub name: String,
    pub util: f64,
    pub mem_used: u64,
    pub mem_total: u64,
    pub temp: Option<f64>,
    pub power: Option<f64>,
    pub power_limit: Option<f64>,
    pub fan: Option<f64>,
    pub mhz: Option<f64>,
    /// Heavy-job holder label (heartbeat < 240 s or `job-heavy-<id>` alive list). [LOCAL]
    pub holder: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcsStats {
    #[serde(deserialize_with = "null_default")]
    pub list: Vec<ProcRow>,
    pub total: u32,
    pub threads: u32,
}

/// BTOP process-table row.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcRow {
    pub pid: i32,
    pub ppid: i32,
    pub name: String,
    pub cmd: String,
    pub user: String,
    pub state: String,
    pub threads: u32,
    /// CPU % (of one core) since the previous tick; `null` on the first sample.
    pub cpu: Option<f64>,
    /// RSS bytes.
    pub mem: u64,
    pub mem_pct: f64,
}

/// NVTOP process row (`nvidia-smi pmon` + `--query-compute-apps`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GpuProc {
    pub gpu: u32,
    pub pid: i32,
    /// `G` (graphics), `C` (compute) or `C+G`.
    #[serde(rename = "type")]
    pub kind: String,
    pub sm: Option<f64>,
    pub mem: Option<f64>,
    pub enc: Option<f64>,
    pub dec: Option<f64>,
    /// VRAM bytes.
    pub vram: Option<u64>,
    pub name: String,
    pub cmd: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CpuDetail {
    /// Per hardware thread (C0..Cn bars + temps).
    #[serde(deserialize_with = "null_default")]
    pub threads: Vec<CpuThread>,
    pub pkg_temp: Option<f64>,
    pub temp_crit: Option<f64>,
    pub governor: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub fans: Vec<Fan>,
    #[serde(deserialize_with = "null_default")]
    pub volts: Vec<Volt>,
    #[serde(deserialize_with = "null_default")]
    pub board_temps: Vec<BoardTemp>,
    pub mhz_avg: Option<f64>,
    pub mhz_max: Option<f64>,
    /// RAPL package watts, `null` when unreadable ("RAPL needs read access").
    pub power: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CpuThread {
    pub id: u32,
    pub core: u32,
    pub pct: f64,
    pub mhz: Option<f64>,
    pub temp: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Fan {
    pub id: String,
    pub label: String,
    pub rpm: Option<f64>,
    pub pwm_pct: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Volt {
    pub label: String,
    pub v: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BoardTemp {
    pub label: String,
    pub c: f64,
}

/// Rate baselines persisted between ticks (`prev-<id>.json`). Collector-owned;
/// modeled here so the file stays compatible with the TS collector.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrevState {
    pub ts: EpochMs,
    pub cpu: serde_json::Value,
    pub net: serde_json::Value,
    pub agents: serde_json::Map<String, serde_json::Value>,
    pub proc_ticks: serde_json::Map<String, serde_json::Value>,
    pub cpu_cores: serde_json::Map<String, serde_json::Value>,
    pub rapl: serde_json::Map<String, serde_json::Value>,
    pub session_models: serde_json::Map<String, serde_json::Value>,
    pub external_ip: serde_json::Value,
    pub topic_summaries: serde_json::Map<String, serde_json::Value>,
    pub ci_by_repo: serde_json::Map<String, serde_json::Value>,
    pub opencode_totals: serde_json::Value,
    pub session_notifications: Vec<crate::notification::TrackedSession>,
}
