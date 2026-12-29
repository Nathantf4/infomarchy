//! MACHINE + PROCESSES · BTOP + NVTOP (`collector.ts` machine section):
//! native `/proc/stat`, `/proc/meminfo`, `/proc/loadavg`, `/proc/uptime`,
//! `/proc/net/dev`, `/sys/class/hwmon`, `/sys/class/powercap`, `df` (btrfs
//! dedupe), ping + LAN/WAN IP (15-min cache), battery, multi-GPU (`nvidia-smi`
//! and `heavyGpuHolders`), NVTOP `gpu_procs`, BTOP per-core `cpu_detail` and top
//! `procs` (redacted commands, CPU% delta from `PrevState`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::str::FromStr;
use std::sync::LazyLock;
use std::time::Duration;

use infomarchy_core::machine::{
    Battery, BoardTemp, CpuDetail, CpuStats, CpuThread, DiskStats, Fan, GpuProc, GpuRow, GpuSummary, MachineStats,
    MemStats, NetStats, PingStats, PrevState, ProcRow, ProcsStats, Volt,
};
use infomarchy_core::redact::{redact_credentials, ui_string};
use regex::Regex;
use tokio::process::Command;

use crate::context::CollectContext;
use crate::data::github::which_in_path;

const MIN_RATE_DT: f64 = 1.0;
const EXTERNAL_IP_TTL_MS: i64 = 15 * 60 * 1000;
const HEAVY_HEARTBEAT_TTL_SECS: f64 = 240.0;
const MAX_CMD_STDOUT: usize = 1024 * 1024;
const KILL_GRACE_MS: u64 = 250;
const DEFAULT_PROC_LIMIT: usize = 60;

static RE_NET_DEV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_.-]{0,14}$").unwrap());
static RE_PING_TIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"time=([\d.]+)").unwrap());
static RE_IW_SSID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"SSID:\s*(.+)").unwrap());
static RE_IW_SIGNAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"signal:\s*(-?\d+)").unwrap());
static RE_IW_FREQ: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"freq:\s*(\d+)").unwrap());
static RE_IW_BITRATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"tx bitrate:\s*([\d.]+)").unwrap());
static RE_DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+$").unwrap());
static RE_FLOAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+(?:\.\d+)?$").unwrap());
static RE_GPU_PROC_TYPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:C|G|C\+G|M|C\+M|G\+M|C\+G\+M)$").unwrap());
static RE_RAPL_ZONE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^intel-rapl:\d+(?::\d+)?$").unwrap());
static RE_SIO_HWMON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:nct|it87|it86|f71|w83)").unwrap());
static RE_TEMP_LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^temp(\d+)_label$").unwrap());
static RE_CORE_NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Core (\d+)$").unwrap());
static RE_FAN_INPUT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^fan(\d+)_input$").unwrap());
static RE_UID_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^Uid:\s+(\d+)").unwrap());

/// Rate baselines carried between ticks (persisted in `prev-<id>.json`).
#[derive(Debug, Default, Clone)]
pub struct MachineState {
    pub prev: PrevState,
}

/// Parsed `/proc/<pid>/stat` fields (`parseProcStat`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProcStat {
    pub comm: String,
    pub state: String,
    pub ppid: i32,
    pub ticks: u64,
    pub threads: u32,
    pub start: u64,
    pub rss_pages: u64,
}

/// Collect full machine stats (CPU, mem, disks, net, ping, battery, GPUs,
/// NVTOP gpu_procs, thermal, uptime, WAN IP, BTOP top procs & cpu_detail)
/// and update `state.prev` baselines in place.
pub async fn collect_machine(ctx: &CollectContext, state: &mut MachineState) -> MachineStats {
    let dt = if state.prev.ts > 0 { (ctx.now - state.prev.ts) as f64 / 1000.0 } else { 0.0 };
    let prev_snapshot = state.prev.clone();
    let mem_s = collect_mem();

    let procs_ctx = ctx.clone();
    let prev_for_procs = prev_snapshot.clone();
    let mem_total = mem_s.total;
    let procs_handle = tokio::task::spawn_blocking(move || {
        collect_top_procs(&procs_ctx, &prev_for_procs, dt, mem_total)
    });

    let detail_ctx = ctx.clone();
    let prev_for_detail = prev_snapshot.clone();
    let detail_handle = tokio::task::spawn_blocking(move || {
        collect_cpu_detail(&detail_ctx, &prev_for_detail, dt)
    });

    let (cpu_res, disks, net_res, ping_s, gpu_res, gpu_procs, ext_ip_res, procs_join, detail_join) = tokio::join!(
        async { collect_cpu(&prev_snapshot, dt) },
        collect_disks(ctx),
        collect_net(&prev_snapshot, dt),
        collect_ping(),
        collect_gpus(),
        collect_gpu_procs(ctx),
        collect_external_ip(ctx, &prev_snapshot),
        procs_handle,
        detail_handle,
    );

    let (procs_stats, proc_ticks) = procs_join.unwrap_or_default();
    let (cpu_detail, raw_cores, raw_rapl) = detail_join.unwrap_or_default();

    // Update PrevState baselines for next tick
    state.prev.cpu = serde_json::json!({
        "idle": cpu_res.1,
        "total": cpu_res.2,
        "pct": cpu_res.0.pct,
    });
    state.prev.net = serde_json::json!({
        "dev": if net_res.dev.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(net_res.dev.clone()) },
        "rx": net_res.rx,
        "tx": net_res.tx,
        "rxRate": net_res.rx_rate,
        "txRate": net_res.tx_rate,
    });
    state.prev.proc_ticks = proc_ticks;
    state.prev.cpu_cores = raw_cores;
    state.prev.rapl = raw_rapl;
    state.prev.external_ip = serde_json::json!({
        "address": ext_ip_res.0,
        "checkedAt": ext_ip_res.1,
    });

    MachineStats {
        cpu: cpu_res.0,
        mem: mem_s,
        disks,
        net: net_res,
        ping: ping_s,
        battery: collect_battery(),
        gpu: gpu_res.0,
        gpus: gpu_res.1,
        temp: collect_temp(),
        uptime: collect_uptime(),
        external_ip: ext_ip_res.0,
        procs: procs_stats,
        gpu_procs,
        cpu_detail,
    }
}

// ---------------------------------------------------------------- CPU & Mem

fn collect_cpu(prev: &PrevState, dt: f64) -> (CpuStats, u64, u64) {
    let stat = read_sys_file("/proc/stat", 65536).unwrap_or_default();
    let first = stat.lines().next().unwrap_or("");
    let nums: Vec<u64> = first.split_whitespace().skip(1).take(8).filter_map(|s| s.parse().ok()).collect();
    let idle = nums.get(3).copied().unwrap_or(0) + nums.get(4).copied().unwrap_or(0);
    let total: u64 = nums.iter().sum();

    let prev_idle = prev.cpu.get("idle").and_then(|v| v.as_u64());
    let prev_total = prev.cpu.get("total").and_then(|v| v.as_u64());
    let prev_pct = prev.cpu.get("pct").and_then(|v| v.as_f64());

    let pct = if let (Some(pi), Some(pt)) = (prev_idle, prev_total)
        && total > pt
        && dt >= MIN_RATE_DT
    {
        let d_idle = idle.saturating_sub(pi) as f64;
        let d_total = (total - pt) as f64;
        Some((100.0 * (1.0 - d_idle / d_total)).clamp(0.0, 100.0))
    } else if dt > 0.0 && dt < MIN_RATE_DT {
        prev_pct
    } else {
        None
    };

    let load_str = read_sys_file("/proc/loadavg", 4096).unwrap_or_else(|| "0 0 0".into());
    let load: Vec<f64> = load_str
        .split_whitespace()
        .take(3)
        .map(|s| s.parse::<f64>().unwrap_or(0.0))
        .collect();
    let cpuinfo = read_sys_file("/proc/cpuinfo", 2 * 1024 * 1024).unwrap_or_default();
    let cores = cpuinfo.lines().filter(|l| l.starts_with("processor")).count() as u32;

    (CpuStats { pct, load, cores }, idle, total)
}

fn collect_mem() -> MemStats {
    let text = read_sys_file("/proc/meminfo", 65536).unwrap_or_default();
    let mut map: HashMap<&str, u64> = HashMap::new();
    for line in text.lines() {
        if let Some((k, rest)) = line.split_once(':') {
            let kb: u64 = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
            map.insert(k.trim(), kb.saturating_mul(1024));
        }
    }
    let total = map.get("MemTotal").copied().unwrap_or(0);
    let avail = map.get("MemAvailable").copied().unwrap_or(0);
    let used = total.saturating_sub(avail);
    let pct = if total > 0 { 100.0 * used as f64 / total as f64 } else { 0.0 };
    let swap_total = map.get("SwapTotal").copied().unwrap_or(0);
    let swap_free = map.get("SwapFree").copied().unwrap_or(0);
    let swap_used = swap_total.saturating_sub(swap_free);
    MemStats { total, used, pct, swap_total, swap_used }
}

// ---------------------------------------------------------------- Disks (`df`, btrfs dedupe)

/// Parse `df -B1 --output=target,size,used,avail` rows, deduping repeated
/// mounts AND btrfs subvolumes that report identical `(size, used)`.
pub fn parse_df_rows(out: &str) -> Vec<DiskStats> {
    let mut seen_mounts: HashSet<String> = HashSet::new();
    let mut res: Vec<DiskStats> = Vec::new();
    for line in out.trim().lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 || !cols[0].starts_with('/') {
            continue;
        }
        let mount = cols[0];
        if !seen_mounts.insert(mount.to_owned()) {
            continue;
        }
        let Ok(size) = cols[1].parse::<u64>() else { continue };
        let Ok(used) = cols[2].parse::<u64>() else { continue };
        let Ok(avail) = cols[3].parse::<u64>() else { continue };
        if size == 0 {
            continue;
        }
        if res.iter().any(|x| x.size == size && x.used == used) {
            continue;
        }
        res.push(DiskStats {
            mount: ui_string(mount, 128),
            size,
            used,
            avail,
            pct: 100.0 * used as f64 / size as f64,
        });
    }
    res
}

async fn collect_disks(ctx: &CollectContext) -> Vec<DiskStats> {
    let home = ctx.home.to_string_lossy().into_owned();
    let out = run_cmd_bounded(
        &["df", "-B1", "--output=target,size,used,avail", "/", &home],
        Duration::from_millis(1500),
    )
    .await;
    parse_df_rows(&out)
}

// ---------------------------------------------------------------- Net, Ping, External IP, Battery

/// Validate a Linux network interface name (IFNAMSIZ <= 15, starts with ASCII alpha).
pub fn valid_net_device(value: &str) -> String {
    if RE_NET_DEV.is_match(value) { value.to_owned() } else { String::new() }
}

/// Fallback byte counter reader from `/proc/net/dev`.
pub fn parse_proc_net_dev(text: &str, dev: &str) -> Option<(u64, u64)> {
    let prefix = format!("{dev}:");
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            let cols: Vec<&str> = rest.split_whitespace().collect();
            if cols.len() >= 9 {
                let rx = cols[0].parse().ok()?;
                let tx = cols[8].parse().ok()?;
                return Some((rx, tx));
            }
        }
    }
    None
}

async fn collect_net(prev: &PrevState, dt: f64) -> NetStats {
    let route = run_cmd_bounded(&["ip", "-j", "route", "get", "1.1.1.1"], Duration::from_millis(800)).await;
    let raw_dev = serde_json::from_str::<serde_json::Value>(&route)
        .ok()
        .and_then(|v| v.as_array()?.first()?.get("dev")?.as_str().map(str::to_owned))
        .unwrap_or_default();
    let dev = valid_net_device(&raw_dev);
    if dev.is_empty() {
        return NetStats::default();
    }

    let rx_sys = read_sys_file(&format!("/sys/class/net/{dev}/statistics/rx_bytes"), 64)
        .and_then(|s| s.trim().parse::<u64>().ok());
    let tx_sys = read_sys_file(&format!("/sys/class/net/{dev}/statistics/tx_bytes"), 64)
        .and_then(|s| s.trim().parse::<u64>().ok());
    let (rx, tx) = match (rx_sys, tx_sys) {
        (Some(r), Some(t)) => (r, t),
        _ => read_sys_file("/proc/net/dev", 65536)
            .and_then(|text| parse_proc_net_dev(&text, &dev))
            .unwrap_or((0, 0)),
    };

    let same_dev = prev.net.get("dev").and_then(|v| v.as_str()) == Some(dev.as_str());
    let (rx_rate, tx_rate) = if same_dev && dt >= MIN_RATE_DT {
        let prx = prev.net.get("rx").and_then(|v| v.as_u64()).unwrap_or(rx);
        let ptx = prev.net.get("tx").and_then(|v| v.as_u64()).unwrap_or(tx);
        (
            rx.saturating_sub(prx) as f64 / dt,
            tx.saturating_sub(ptx) as f64 / dt,
        )
    } else if same_dev && dt > 0.0 && dt < MIN_RATE_DT {
        (
            prev.net.get("rxRate").and_then(|v| v.as_f64()).unwrap_or(0.0),
            prev.net.get("txRate").and_then(|v| v.as_f64()).unwrap_or(0.0),
        )
    } else {
        (0.0, 0.0)
    };

    let wireless = Path::new(&format!("/sys/class/net/{dev}/wireless")).exists();
    let mut ssid = None;
    let mut signal = None;
    let mut freq = None;
    let mut bitrate = None;
    if wireless {
        let link = run_cmd_bounded(&["iw", "dev", &dev, "link"], Duration::from_millis(800)).await;
        ssid = RE_IW_SSID.captures(&link).map(|c| c[1].trim().to_owned()).filter(|s| !s.is_empty());
        signal = RE_IW_SIGNAL.captures(&link).and_then(|c| c[1].parse::<i32>().ok());
        freq = RE_IW_FREQ.captures(&link).and_then(|c| c[1].parse::<f64>().ok());
        bitrate = RE_IW_BITRATE.captures(&link).and_then(|c| c[1].parse::<f64>().ok());
        if signal.is_none()
            && let Some(w) = read_sys_file("/proc/net/wireless", 16384)
        {
            let needle = format!("{dev}:");
            if let Some(line) = w.lines().find(|l| l.contains(&needle)) {
                signal = line
                    .split_whitespace()
                    .nth(3)
                    .and_then(|s| s.trim_end_matches('.').parse::<f64>().ok())
                    .map(|f| f as i32);
            }
        }
    }

    let ip_out = run_cmd_bounded(&["ip", "-j", "-4", "addr", "show", &dev], Duration::from_millis(800)).await;
    let addr = serde_json::from_str::<serde_json::Value>(&ip_out)
        .ok()
        .and_then(|v| {
            v.as_array()?
                .first()?
                .get("addr_info")?
                .as_array()?
                .first()?
                .get("local")?
                .as_str()
                .map(str::to_owned)
        });

    NetStats { dev, wireless, ssid, signal, freq, bitrate, addr, rx, tx, rx_rate, tx_rate }
}

async fn collect_ping() -> PingStats {
    let out = run_cmd_bounded(&["ping", "-n", "-c", "1", "-W", "1", "1.1.1.1"], Duration::from_millis(1500)).await;
    let ms = RE_PING_TIME
        .captures(&out)
        .and_then(|c| c[1].parse::<f64>().ok())
        .filter(|m| m.is_finite() && *m >= 0.0 && *m < 60_000.0);
    PingStats { host: "1.1.1.1".into(), label: "cloudflare".into(), ms, ok: ms.is_some() }
}

/// Extract a valid IPv4/IPv6 address from Cloudflare's `/cdn-cgi/trace` output.
pub fn parse_external_ip_trace(value: &str) -> Option<String> {
    let line = value.lines().find(|l| l.starts_with("ip="))?;
    let addr = line.strip_prefix("ip=")?.trim();
    if addr.len() > 64 {
        return None;
    }
    IpAddr::from_str(addr).ok().map(|_| addr.to_owned())
}

/// Fresh iff `0 <= now - checked_at < 15 min` (for both success and failure).
pub fn external_ip_cache_fresh(checked_at: i64, now: i64) -> bool {
    checked_at > 0 && now >= checked_at && now - checked_at < EXTERNAL_IP_TTL_MS
}

async fn collect_external_ip(ctx: &CollectContext, prev: &PrevState) -> (Option<String>, i64) {
    let cached_addr = prev.external_ip.get("address").and_then(|v| v.as_str()).map(str::to_owned);
    let cached_at = prev.external_ip.get("checkedAt").and_then(|v| v.as_i64()).unwrap_or(0);
    if external_ip_cache_fresh(cached_at, ctx.now) {
        return (cached_addr, cached_at);
    }
    if ctx.env.skip_external_ip {
        return (cached_addr, ctx.now);
    }
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(1200))
        .build()
    {
        Ok(c) => c,
        Err(_) => return (cached_addr, ctx.now),
    };
    let fetched = async {
        let mut resp = client.get("https://1.1.1.1/cdn-cgi/trace").send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.ok()? {
            if bytes.len().saturating_add(chunk.len()) > 16 * 1024 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }
    .await;
    match fetched {
        Some(trace) => (parse_external_ip_trace(&trace), ctx.now),
        None => (cached_addr, ctx.now),
    }
}

fn collect_battery() -> Option<Battery> {
    let entries = std::fs::read_dir("/sys/class/power_supply").ok()?;
    let mut dirs: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    dirs.sort();
    for name in dirs {
        let base = format!("/sys/class/power_supply/{name}");
        if read_sys_file(&format!("{base}/type"), 64).as_deref().map(str::trim) != Some("Battery") {
            continue;
        }
        let cap_str = read_sys_file(&format!("{base}/capacity"), 64)?;
        let Ok(pct) = cap_str.trim().parse::<f64>() else { continue };
        let status = read_sys_file(&format!("{base}/status"), 64).unwrap_or_default().trim().to_owned();
        let charging = status.eq_ignore_ascii_case("Charging");
        let power = read_sys_file(&format!("{base}/power_now"), 64)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .map(|uw| uw / 1_000_000.0);
        return Some(Battery { name, pct, status, charging, power });
    }
    None
}

// ---------------------------------------------------------------- GPUs + heavyGpuHolders + NVTOP

/// Legacy single-GPU parser (`parseGpuLine`: `name, util, memUsed MiB, memTotal MiB, temp`).
pub fn parse_gpu_line(out: &str) -> Option<GpuSummary> {
    let line = out.trim().lines().next()?;
    let cols: Vec<&str> = line.split(',').map(str::trim).collect();
    if cols.len() < 5 || cols[0].is_empty() {
        return None;
    }
    let nums: Vec<f64> = cols[1..5].iter().filter_map(|s| s.parse::<f64>().ok()).collect();
    if nums.len() != 4 || !nums.iter().all(|n| n.is_finite() && *n >= 0.0) || nums[2] <= 0.0 {
        return None;
    }
    Some(GpuSummary {
        name: ui_string(cols[0], 96),
        util: nums[0],
        mem_used: (nums[1] * 1_048_576.0) as u64,
        mem_total: (nums[2] * 1_048_576.0) as u64,
        temp: Some(nums[3]),
    })
}

/// Multi-GPU parser (`parseGpuLines`: `index, uuid, name, util, memUsed, memTotal, temp[, power, limit, fan, mhz]`).
pub fn parse_gpu_lines(out: &str) -> Vec<GpuRow> {
    let mut rows = Vec::new();
    for line in out.trim().lines() {
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 7 || !RE_DIGITS.is_match(cols[0]) || cols[2].is_empty() {
            continue;
        }
        let Ok(index) = cols[0].parse::<u32>() else { continue };
        let nums: Vec<f64> = cols[3..7].iter().filter_map(|s| s.parse::<f64>().ok()).collect();
        if nums.len() != 4 || !nums.iter().all(|n| n.is_finite() && *n >= 0.0) || nums[2] <= 0.0 {
            continue;
        }
        let opt_num = |i: usize| -> Option<f64> {
            cols.get(i).and_then(|s| (!s.is_empty()).then(|| s.parse::<f64>().ok()).flatten()).filter(|n| n.is_finite())
        };
        rows.push(GpuRow {
            index,
            uuid: ui_string(cols[1], 96),
            name: ui_string(cols[2], 96),
            util: nums[0],
            mem_used: (nums[1] * 1_048_576.0) as u64,
            mem_total: (nums[2] * 1_048_576.0) as u64,
            temp: Some(nums[3]),
            power: opt_num(7),
            power_limit: opt_num(8),
            fan: opt_num(9),
            mhz: opt_num(10),
            holder: None,
        });
    }
    rows
}

/// `heavyGpuHolders(records, nowSec, alive)`: maps `"laptop:<idx>"` / `"upstairs:<idx>"`
/// to deduped active lane names.
pub fn heavy_gpu_holders(
    records: &[serde_json::Value],
    now_sec: f64,
    alive: Option<&[String]>,
) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rec in records {
        let Some(obj) = rec.as_object() else { continue };
        let Some(gpu) = obj.get("gpu").and_then(|v| v.as_str()) else { continue };
        let Some(id) = obj.get("id").and_then(|v| v.as_str()) else { continue };
        let Some(state) = obj.get("state").and_then(|v| v.as_str()) else { continue };
        if state != "running" && state != "detached" {
            continue;
        }
        let held = if gpu.starts_with("upstairs:")
            && let Some(alive_list) = alive
        {
            let needle = format!("job-heavy-{id}");
            alive_list.iter().any(|s| s == &needle)
        } else {
            let hb = obj.get("heartbeat").and_then(|v| v.as_f64()).unwrap_or(0.0);
            state == "running" && (now_sec - hb) < HEAVY_HEARTBEAT_TTL_SECS
        };
        if !held {
            continue;
        }
        let raw_lane = obj.get("lane").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or(id);
        let base = Path::new(raw_lane).file_name().and_then(|s| s.to_str()).unwrap_or(raw_lane);
        let trimmed = base.strip_prefix("recon_").unwrap_or(base);
        let lane = ui_string(trimmed, 48);
        let entry = out.entry(gpu.to_owned()).or_default();
        if !entry.contains(&lane) {
            entry.push(lane);
        }
    }
    out
}

fn read_heavy_registry() -> Vec<serde_json::Value> {
    let uid = nix::unistd::Uid::current().as_raw();
    let dir = format!("/tmp/heavy-{uid}/jobs");
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Some(text) = read_regular_nofollow(&path, 256 * 1024)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&text)
        {
            records.push(val);
        }
    }
    records
}

async fn collect_gpus() -> (Option<GpuSummary>, Vec<GpuRow>) {
    if !which_in_path("nvidia-smi") {
        return (None, Vec::new());
    }
    let out = run_cmd_bounded(
        &[
            "nvidia-smi",
            "--query-gpu=index,uuid,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,power.limit,fan.speed,clocks.sm",
            "--format=csv,noheader,nounits",
        ],
        Duration::from_millis(1200),
    )
    .await;
    let mut all = parse_gpu_lines(&out);
    if !all.is_empty() {
        let now_sec = infomarchy_core::now_ms() as f64 / 1000.0;
        let holders = heavy_gpu_holders(&read_heavy_registry(), now_sec, None);
        for g in &mut all {
            let key = format!("laptop:{}", g.index);
            if let Some(lanes) = holders.get(&key)
                && !lanes.is_empty()
            {
                g.holder = Some(lanes.join(" + "));
            }
        }
    }
    let first = all.first().map(|f| GpuSummary {
        name: f.name.clone(),
        util: f.util,
        mem_used: f.mem_used,
        mem_total: f.mem_total,
        temp: f.temp,
    });
    (first, all)
}

/// Parse `nvidia-smi pmon -c 1 -s um` rows for NVTOP.
pub fn parse_gpu_pmon(out: &str) -> Vec<GpuProc> {
    let parse_num = |s: &str| -> Option<f64> { RE_FLOAT.is_match(s).then(|| s.parse().ok()).flatten() };
    let mut cols: Vec<String> = Vec::new();
    let mut rows = Vec::new();
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix('#') {
            if cols.is_empty() {
                cols = rest.split_whitespace().map(str::to_owned).collect();
            }
            continue;
        }
        let r: Vec<&str> = line.split_whitespace().collect();
        if r.len() < 4 || !RE_DIGITS.is_match(r[0]) || !RE_DIGITS.is_match(r[1]) || !RE_GPU_PROC_TYPE.is_match(r[2]) {
            continue;
        }
        let Ok(gpu) = r[0].parse::<u32>() else { continue };
        let Ok(pid) = r[1].parse::<i32>() else { continue };
        let at = |col: &str| -> &str {
            cols.iter()
                .position(|c| c == col)
                .and_then(|i| r.get(i).copied())
                .unwrap_or("-")
        };
        let name_at = cols.iter().position(|c| c == "command").unwrap_or(r.len() - 1);
        let raw_name = if name_at < r.len() { r[name_at..].join(" ") } else { String::new() };
        rows.push(GpuProc {
            gpu,
            pid,
            kind: r[2].to_owned(),
            sm: parse_num(at("sm")),
            mem: parse_num(at("mem")),
            enc: parse_num(at("enc")),
            dec: parse_num(at("dec")),
            vram: parse_num(at("fb")).map(|fb| (fb * 1_048_576.0) as u64),
            name: ui_string(&raw_name, 64),
            cmd: String::new(),
        });
    }
    rows
}

async fn collect_gpu_procs(ctx: &CollectContext) -> Vec<GpuProc> {
    if !which_in_path("nvidia-smi") {
        return Vec::new();
    }
    let out = run_cmd_bounded(&["nvidia-smi", "pmon", "-c", "1", "-s", "um"], Duration::from_millis(2500)).await;
    let mut rows = parse_gpu_pmon(&out);
    for r in &mut rows {
        if let Some(proc_info) = ctx.procs.get(r.pid) {
            if !proc_info.cmd.is_empty() {
                r.cmd = ui_string(&redact_credentials(&proc_info.cmd.join(" ")), 200);
            }
            if !proc_info.comm.is_empty() {
                r.name = ui_string(&proc_info.comm, 32);
            }
        } else {
            if let Some(cmdline) = read_proc_cmdline(r.pid) {
                r.cmd = ui_string(&redact_credentials(&cmdline), 200);
            }
            if let Some(stat) = read_sys_file(&format!("/proc/{}/stat", r.pid), 4096).and_then(|s| parse_proc_stat(&s)) {
                r.name = ui_string(&stat.comm, 32);
            }
        }
    }
    rows.sort_by(|a, b| {
        b.sm.unwrap_or(0.0)
            .partial_cmp(&a.sm.unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.vram.unwrap_or(0).cmp(&a.vram.unwrap_or(0)))
    });
    rows
}

// ---------------------------------------------------------------- Thermal & Uptime

fn collect_temp() -> Option<f64> {
    let entries = std::fs::read_dir("/sys/class/thermal").ok()?;
    let mut best: Option<f64> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_s) = name.to_str() else { continue };
        if !name_s.starts_with("thermal_zone") {
            continue;
        }
        if let Some(t_str) = read_sys_file(&format!("/sys/class/thermal/{name_s}/temp"), 64)
            && let Ok(milli) = t_str.trim().parse::<f64>()
        {
            let c = milli / 1000.0;
            if c > 0.0 && best.is_none_or(|b| c > b) {
                best = Some(c);
            }
        }
    }
    best
}

fn collect_uptime() -> Option<f64> {
    let text = read_sys_file("/proc/uptime", 256)?;
    text.split_whitespace().next()?.parse::<f64>().ok().filter(|v| v.is_finite())
}

// ---------------------------------------------------------------- BTOP CPU detail

fn hwmon_by_name() -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/hwmon") else { return out };
    let mut names: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    names.sort();
    for h in names {
        let dir = format!("/sys/class/hwmon/{h}");
        if let Some(name) = read_sys_file(&format!("{dir}/name"), 128) {
            let trimmed = name.trim().to_owned();
            if !trimmed.is_empty() {
                out.entry(trimmed).or_insert(dir);
            }
        }
    }
    out
}

fn read_num(path: &str) -> Option<f64> {
    let text = read_sys_file(path, 128)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn collect_cpu_detail(
    ctx: &CollectContext,
    prev: &PrevState,
    dt: f64,
) -> (CpuDetail, serde_json::Map<String, serde_json::Value>, serde_json::Map<String, serde_json::Value>) {
    let hw = hwmon_by_name();
    let stat = read_sys_file("/proc/stat", 131_072).unwrap_or_default();

    let mut core_temp: HashMap<u32, f64> = HashMap::new();
    let mut pkg_temp: Option<f64> = None;
    let mut temp_crit: Option<f64> = None;

    if let Some(dir) = hw.get("coretemp")
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(fname_s) = fname.to_str() else { continue };
            let Some(caps) = RE_TEMP_LABEL.captures(fname_s) else { continue };
            let idx = &caps[1];
            let label = read_sys_file(&format!("{dir}/{fname_s}"), 128).unwrap_or_default();
            let label = label.trim();
            let Some(t) = read_num(&format!("{dir}/temp{idx}_input")) else { continue };
            if let Some(c) = RE_CORE_NUM.captures(label)
                && let Ok(core_id) = c[1].parse::<u32>()
            {
                core_temp.insert(core_id, t / 1000.0);
            } else if label.starts_with("Package") {
                pkg_temp = Some(t / 1000.0);
                temp_crit = read_num(&format!("{dir}/temp{idx}_crit")).map(|c| c / 1000.0);
            }
        }
    }

    let mut raw_cores = serde_json::Map::new();
    let mut threads = Vec::new();
    for line in stat.lines() {
        let Some(rest) = line.strip_prefix("cpu") else { continue };
        let Some((id_str, fields)) = rest.split_once(' ') else { continue };
        if id_str.is_empty() || !id_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(id) = id_str.parse::<u32>() else { continue };
        let nums: Vec<u64> = fields.split_whitespace().take(8).filter_map(|s| s.parse().ok()).collect();
        let idle = nums.get(3).copied().unwrap_or(0) + nums.get(4).copied().unwrap_or(0);
        let total: u64 = nums.iter().sum();
        raw_cores.insert(id.to_string(), serde_json::json!({ "idle": idle, "total": total }));

        let pct = prev
            .cpu_cores
            .get(&id.to_string())
            .and_then(|b| Some((b.get("idle")?.as_u64()?, b.get("total")?.as_u64()?)))
            .filter(|&(_, pt)| total > pt && dt >= MIN_RATE_DT)
            .map(|(pi, pt)| (100.0 * (1.0 - idle.saturating_sub(pi) as f64 / (total - pt) as f64)).clamp(0.0, 100.0))
            .unwrap_or(0.0);

        let mhz = read_num(&format!("/sys/devices/system/cpu/cpu{id}/cpufreq/scaling_cur_freq")).map(|k| k / 1000.0);
        let core = read_num(&format!("/sys/devices/system/cpu/cpu{id}/topology/core_id"))
            .map(|c| c as u32)
            .unwrap_or(id);
        let temp = core_temp.get(&core).copied();
        threads.push(CpuThread { id, core, pct, mhz, temp });
    }

    // RAPL package watts (root-only by default; None when unreadable)
    let mut raw_rapl = serde_json::Map::new();
    let mut power_by_name: HashMap<String, f64> = HashMap::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/powercap") {
        for entry in entries.flatten() {
            let zone = entry.file_name();
            let Some(zone_s) = zone.to_str() else { continue };
            if !RE_RAPL_ZONE.is_match(zone_s) {
                continue;
            }
            let Some(energy) = read_num(&format!("/sys/class/powercap/{zone_s}/energy_uj")) else { continue };
            let name = read_sys_file(&format!("/sys/class/powercap/{zone_s}/name"), 64)
                .unwrap_or_default()
                .trim()
                .to_owned();
            if let Some(n) = serde_json::Number::from_f64(energy) {
                raw_rapl.insert(zone_s.to_owned(), serde_json::Value::Number(n));
            }
            if let Some(before) = prev.rapl.get(zone_s).and_then(|v| v.as_f64())
                && dt >= MIN_RATE_DT
            {
                let range = read_num(&format!("/sys/class/powercap/{zone_s}/max_energy_range_uj")).unwrap_or(0.0);
                let delta = if energy >= before { energy - before } else { energy + range - before };
                if delta >= 0.0 {
                    power_by_name.insert(name, delta / 1e6 / dt);
                }
            }
        }
    }

    // Super-I/O fans, Vcore, board/socket temps
    let fan_names: HashMap<String, String> = read_regular_nofollow(&ctx.state_dir.join("fans.json"), 4096)
        .and_then(|t| serde_json::from_str::<HashMap<String, String>>(&t).ok())
        .unwrap_or_default();
    let mut fans: Vec<(u32, Fan)> = Vec::new();
    let mut volts = Vec::new();
    let mut board_temps = Vec::new();

    if let Some((_, dir)) = hw.iter().find(|(n, _)| RE_SIO_HWMON.is_match(n)) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let fname = entry.file_name();
                let Some(fname_s) = fname.to_str() else { continue };
                if let Some(caps) = RE_FAN_INPUT.captures(fname_s) {
                    let num_s = &caps[1];
                    let Some(rpm) = read_num(&format!("{dir}/{fname_s}")).filter(|&r| r > 0.0) else { continue };
                    let pwm_pct = read_num(&format!("{dir}/pwm{num_s}")).map(|p| (p / 2.55).round());
                    let id = format!("fan{num_s}");
                    let label = fan_names
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| if num_s == "1" { "CPU".into() } else { id.clone() });
                    let idx: u32 = num_s.parse().unwrap_or(u32::MAX);
                    fans.push((idx, Fan { id, label: ui_string(&label, 16), rpm: Some(rpm), pwm_pct }));
                } else if let Some(caps) = RE_TEMP_LABEL.captures(fname_s) {
                    let label = read_sys_file(&format!("{dir}/{fname_s}"), 64).unwrap_or_default();
                    let label = label.trim();
                    if (label == "SYSTIN" || label == "CPUTIN")
                        && let Some(t) = read_num(&format!("{dir}/temp{}_input", &caps[1]))
                    {
                        board_temps.push(BoardTemp {
                            label: if label == "SYSTIN" { "board".into() } else { "socket".into() },
                            c: t / 1000.0,
                        });
                    }
                }
            }
        }
        fans.sort_by_key(|(idx, _)| *idx);
        if let Some(vcore) = read_num(&format!("{dir}/in0_input")) {
            volts.push(Volt { label: "Vcore".into(), v: vcore / 1000.0 });
        }
    }

    let governor = read_sys_file("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor", 64)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let mhz_vals: Vec<f64> = threads.iter().filter_map(|t| t.mhz).collect();
    let mhz_avg = (!mhz_vals.is_empty()).then(|| mhz_vals.iter().sum::<f64>() / mhz_vals.len() as f64);
    let mhz_max = mhz_vals.into_iter().reduce(f64::max);
    let power = power_by_name.get("package-0").copied();

    (
        CpuDetail {
            threads,
            pkg_temp,
            temp_crit,
            governor,
            fans: fans.into_iter().map(|(_, f)| f).collect(),
            volts,
            board_temps,
            mhz_avg,
            mhz_max,
            power,
        },
        raw_cores,
        raw_rapl,
    )
}

// ---------------------------------------------------------------- BTOP Process table

/// Parse `/proc/<pid>/stat` safely even when `comm` contains spaces, parens,
/// or non-ASCII UTF-8 bytes.
pub fn parse_proc_stat(stat: &str) -> Option<ParsedProcStat> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = stat.get(open + 1..close)?;
    let rest = stat.get(close + 1..)?.strip_prefix(' ')?;
    let f: Vec<&str> = rest.split(' ').collect();
    if f.len() < 22 {
        return None;
    }
    let utime: u64 = f[11].parse().ok()?;
    let stime: u64 = f[12].parse().ok()?;
    Some(ParsedProcStat {
        comm: comm.to_owned(),
        state: f[0].to_owned(),
        ppid: f[1].parse().ok()?,
        ticks: utime.saturating_add(stime),
        threads: f[17].parse().ok()?,
        start: f[19].parse().ok()?,
        rss_pages: f[21].parse().ok()?,
    })
}

fn passwd_uids() -> HashMap<u32, String> {
    let mut map = HashMap::new();
    let Some(text) = read_sys_file("/etc/passwd", 256 * 1024) else { return map };
    for line in text.lines() {
        let mut parts = line.split(':');
        let Some(name) = parts.next() else { continue };
        let _pw = parts.next();
        if let Some(uid_s) = parts.next()
            && let Ok(uid) = uid_s.parse::<u32>()
        {
            map.insert(uid, name.to_owned());
        }
    }
    map
}

/// Build BTOP process rows from a scanned [`crate::ProcTable`], skipping kernel
/// threads (empty `p.cmd`) to match TS `collector.ts:720` (`scanProcs`).
pub fn top_procs_from_table(
    procs: &crate::ProcTable,
    prev: &PrevState,
    dt: f64,
    mem_total: u64,
    uids: &HashMap<u32, String>,
) -> (ProcsStats, serde_json::Map<String, serde_json::Value>) {
    let clk_tck = procs.clk_tck.max(1) as f64;
    let mut ticks_map = serde_json::Map::new();
    let mut rows: Vec<ProcRow> = Vec::new();
    let mut total_threads: u32 = 0;

    for p in procs.procs.values() {
        if p.cmd.is_empty() {
            continue;
        }
        let key = format!("{}:{}", p.pid, p.start_ticks);
        ticks_map.insert(key.clone(), serde_json::Value::from(p.cpu_ticks));
        total_threads = total_threads.saturating_add(p.threads);
        let cpu = prev
            .proc_ticks
            .get(&key)
            .and_then(|v| v.as_u64())
            .filter(|_| dt >= MIN_RATE_DT)
            .map(|before| (100.0 * p.cpu_ticks.saturating_sub(before) as f64 / clk_tck / dt).max(0.0));
        let user = uids.get(&p.uid).cloned().unwrap_or_else(|| p.uid.to_string());
        let cmd = ui_string(&redact_credentials(&p.cmd.join(" ")), 200);
        let mem_pct = if mem_total > 0 { 100.0 * p.rss as f64 / mem_total as f64 } else { 0.0 };
        rows.push(ProcRow {
            pid: p.pid,
            ppid: p.ppid,
            name: ui_string(&p.comm, 32),
            cmd,
            user: ui_string(&user, 24),
            state: p.state.to_string(),
            threads: p.threads,
            cpu,
            mem: p.rss,
            mem_pct,
        });
    }

    finalize_proc_rows(rows, total_threads, ticks_map)
}

fn finalize_proc_rows(
    mut rows: Vec<ProcRow>,
    total_threads: u32,
    ticks_map: serde_json::Map<String, serde_json::Value>,
) -> (ProcsStats, serde_json::Map<String, serde_json::Value>) {
    let total = rows.len() as u32;
    rows.sort_by(|a, b| {
        b.cpu
            .unwrap_or(0.0)
            .partial_cmp(&a.cpu.unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.mem.cmp(&a.mem))
    });
    let by_cpu: Vec<ProcRow> = rows.iter().take(DEFAULT_PROC_LIMIT).cloned().collect();
    let mut by_mem = rows;
    by_mem.sort_by_key(|a| std::cmp::Reverse(a.mem));

    let mut seen = HashSet::new();
    let mut list = Vec::with_capacity(DEFAULT_PROC_LIMIT * 2);
    for r in by_cpu.into_iter().chain(by_mem.into_iter().take(DEFAULT_PROC_LIMIT)) {
        if seen.insert(r.pid) {
            list.push(r);
        }
    }

    (ProcsStats { list, total, threads: total_threads }, ticks_map)
}

fn collect_top_procs(
    ctx: &CollectContext,
    prev: &PrevState,
    dt: f64,
    mem_total: u64,
) -> (ProcsStats, serde_json::Map<String, serde_json::Value>) {
    let uids = passwd_uids();
    if !ctx.procs.procs.is_empty() {
        return top_procs_from_table(&ctx.procs, prev, dt, mem_total, &uids);
    }

    let clk_tck = ctx.procs.clk_tck.max(1) as f64;
    let mut ticks_map = serde_json::Map::new();
    let mut rows: Vec<ProcRow> = Vec::new();
    let mut total_threads: u32 = 0;

    if let Ok(entries) = std::fs::read_dir("/proc") {
        // Fallback direct /proc read when ProcTable is empty; skip kernel threads (empty cmdline)
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(pid_s) = fname.to_str() else { continue };
            if !RE_DIGITS.is_match(pid_s) {
                continue;
            }
            let Ok(pid) = pid_s.parse::<i32>() else { continue };
            let Some(cmdline) = read_proc_cmdline(pid) else { continue };
            let Some(stat_str) = read_sys_file(&format!("/proc/{pid}/stat"), 4096) else { continue };
            let Some(s) = parse_proc_stat(&stat_str) else { continue };
            let key = format!("{pid}:{}", s.start);
            ticks_map.insert(key.clone(), serde_json::Value::from(s.ticks));
            total_threads = total_threads.saturating_add(s.threads);
            let cpu = prev
                .proc_ticks
                .get(&key)
                .and_then(|v| v.as_u64())
                .filter(|_| dt >= MIN_RATE_DT)
                .map(|before| (100.0 * s.ticks.saturating_sub(before) as f64 / clk_tck / dt).max(0.0));
            let uid_num = read_sys_file(&format!("/proc/{pid}/status"), 4096)
                .and_then(|st| RE_UID_LINE.captures(&st).and_then(|c| c[1].parse::<u32>().ok()));
            let user = uid_num
                .map(|u| uids.get(&u).cloned().unwrap_or_else(|| u.to_string()))
                .unwrap_or_default();
            let cmd = ui_string(&redact_credentials(&cmdline), 200);
            let mem = s.rss_pages.saturating_mul(4096);
            let mem_pct = if mem_total > 0 { 100.0 * mem as f64 / mem_total as f64 } else { 0.0 };
            rows.push(ProcRow {
                pid,
                ppid: s.ppid,
                name: ui_string(&s.comm, 32),
                cmd,
                user: ui_string(&user, 24),
                state: s.state,
                threads: s.threads,
                cpu,
                mem,
                mem_pct,
            });
        }
    }

    finalize_proc_rows(rows, total_threads, ticks_map)
}

fn read_proc_cmdline(pid: i32) -> Option<String> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let parts: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

// ---------------------------------------------------------------- Subprocess & file helpers

/// Terminate a child process cleanly: `SIGTERM`, wait up to `grace`, then
/// `SIGKILL` if still alive, and reap.
pub async fn terminate_with_grace(child: &mut tokio::process::Child, grace: Duration) -> Option<std::process::ExitStatus> {
    if let Ok(Some(st)) = child.try_wait() {
        return Some(st);
    }
    if let Some(pid) = child.id() {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), nix::sys::signal::Signal::SIGTERM);
    }
    if let Ok(Ok(st)) = tokio::time::timeout(grace, child.wait()).await {
        return Some(st);
    }
    let _ = child.kill().await;
    tokio::time::timeout(grace, child.wait()).await.ok().and_then(Result::ok)
}

async fn run_cmd_bounded(argv: &[&str], timeout: Duration) -> String {
    let Some((prog, args)) = argv.split_first() else { return String::new() };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let Ok(mut child) = cmd.spawn() else { return String::new() };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = terminate_with_grace(&mut child, Duration::from_millis(KILL_GRACE_MS)).await;
        return String::new();
    };
    let read_fut = async {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match stdout.read(&mut chunk).await {
                Ok(0) => return Some(buf),
                Ok(n) => {
                    if buf.len().saturating_add(n) > MAX_CMD_STDOUT {
                        return None;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                Err(_) => return None,
            }
        }
    };
    match tokio::time::timeout(timeout, read_fut).await {
        Ok(Some(bytes)) => {
            let _ = tokio::time::timeout(Duration::from_millis(KILL_GRACE_MS), child.wait()).await;
            let _ = terminate_with_grace(&mut child, Duration::from_millis(KILL_GRACE_MS)).await;
            String::from_utf8_lossy(&bytes).into_owned()
        }
        _ => {
            let _ = terminate_with_grace(&mut child, Duration::from_millis(KILL_GRACE_MS)).await;
            String::new()
        }
    }
}

fn read_sys_file(path: &str, limit: u64) -> Option<String> {
    let flags = nix::fcntl::OFlag::O_NONBLOCK.bits();
    let file = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path).ok()?;
    let mut buf = Vec::new();
    file.take(limit + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > limit {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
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
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn k1_parse_gpu_line_valid_and_garbage() {
        let g = parse_gpu_line("NVIDIA RTX 4050 Laptop GPU, 12, 1024, 6144, 51").unwrap();
        assert_eq!(g.name, "NVIDIA RTX 4050 Laptop GPU");
        assert_eq!(g.util, 12.0);
        assert_eq!(g.mem_used, 1024 * 1_048_576);
        assert_eq!(g.mem_total, 6144 * 1_048_576);
        assert_eq!(g.temp, Some(51.0));
        for bad in [",,,,", "x,y", "GPU, NaN, 10, 20, 30", "GPU, 1, 10, 0, 30", ""] {
            assert!(parse_gpu_line(bad).is_none(), "expected None for {bad:?}");
        }
    }

    #[test]
    fn k2_parse_gpu_lines_and_heavy_gpu_holders() {
        let out = "\
0, GPU-aaaa, NVIDIA RTX 2070 SUPER, 30, 1400, 8192, 42, 85.4, 240.0, 100, 2025
1, GPU-bbbb, NVIDIA RTX 4070, 88, 6000, 12288, 65, [N/A], 200, 75, 2500
junk, line, here
";
        let rows = parse_gpu_lines(out);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].index, 0);
        assert_eq!(rows[0].uuid, "GPU-aaaa");
        assert_eq!(rows[0].power, Some(85.4));
        assert_eq!(rows[0].power_limit, Some(240.0));
        assert_eq!(rows[0].fan, Some(100.0));
        assert_eq!(rows[0].mhz, Some(2025.0));
        assert_eq!(rows[1].index, 1);
        assert_eq!(rows[1].power, None);
        assert_eq!(rows[1].mem_total, 12288 * 1_048_576);

        let now_sec = 10_000.0;
        let records = vec![
            serde_json::json!({ "id": "job1", "lane": "/home/n/quant/recon_r31_gpu", "gpu": "laptop:1", "state": "running", "heartbeat": 9900.0 }),
            serde_json::json!({ "id": "job2", "lane": "stale_lane", "gpu": "laptop:0", "state": "running", "heartbeat": 9700.0 }),
            serde_json::json!({ "id": "recon_z-up-4", "lane": "recon_z", "gpu": "upstairs:0", "state": "detached", "heartbeat": 1000.0 }),
            serde_json::json!({ "id": "done1", "lane": "done", "gpu": "laptop:1", "state": "finished", "heartbeat": 9999.0 }),
        ];
        let local_only = heavy_gpu_holders(&records, now_sec, None);
        assert_eq!(local_only.get("laptop:1"), Some(&vec!["r31_gpu".to_owned()]));
        assert!(!local_only.contains_key("laptop:0"));
        assert!(!local_only.contains_key("upstairs:0"));

        let alive = vec!["job-heavy-recon_z-up-4".to_owned()];
        let with_up = heavy_gpu_holders(&records, now_sec, Some(&alive));
        assert_eq!(with_up.get("laptop:1"), Some(&vec!["r31_gpu".to_owned()]));
        assert_eq!(with_up.get("upstairs:0"), Some(&vec!["z".to_owned()]));
    }

    #[test]
    fn k3_parse_df_rows_btrfs_dedupe() {
        let df_out = "\
Mounted on     1B-blocks        Used        Avail
/          1000000000000 400000000000 600000000000
/home      1000000000000 400000000000 600000000000
/boot       100000000000  30000000000  70000000000
/          1000000000000 400000000000 600000000000
relative     50000000000  10000000000  40000000000
/bad         notanumber   100          200
";
        let rows = parse_df_rows(df_out);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].mount, "/");
        assert!((rows[0].pct - 40.0).abs() < 1e-6);
        assert_eq!(rows[1].mount, "/boot");
        assert!((rows[1].pct - 30.0).abs() < 1e-6);
        assert!(parse_df_rows("").is_empty());
    }

    #[test]
    fn parse_proc_stat_gpu_pmon_net_and_external_ip() {
        let stat = "1234 (my (weird) proc) S 1 1234 1234 0 -1 4194304 10 0 0 0 150 50 0 0 20 0 4 0 99999 100000 256 18446744073709551615";
        let parsed = parse_proc_stat(stat).unwrap();
        assert_eq!(parsed.comm, "my (weird) proc");
        assert_eq!(parsed.state, "S");
        assert_eq!(parsed.ppid, 1);
        assert_eq!(parsed.ticks, 200);
        assert_eq!(parsed.threads, 4);
        assert_eq!(parsed.start, 99999);
        assert_eq!(parsed.rss_pages, 256);
        // Malformed UTF-8 immediately after ')' must never panic
        assert!(parse_proc_stat("12 (foo)érest").is_none());

        // P1-2: kernel threads (empty cmd) are excluded from procs list, total, and thread sum
        let mut tbl = crate::ProcTable { clk_tck: 100, ..Default::default() };
        tbl.procs.insert(2, crate::Proc { pid: 2, ppid: 0, comm: "kthreadd".into(), cmd: vec![], state: 'S', threads: 1, ..Default::default() });
        tbl.procs.insert(3, crate::Proc { pid: 3, ppid: 2, comm: "kworker/0:0".into(), cmd: vec![], state: 'I', threads: 1, ..Default::default() });
        tbl.procs.insert(100, crate::Proc {
            pid: 100,
            ppid: 1,
            comm: "python".into(),
            cmd: vec!["python".into(), "train.py".into()],
            state: 'R',
            uid: 1000,
            threads: 4,
            start_ticks: 500,
            cpu_ticks: 300,
            rss: 1024 * 1024,
            ..Default::default()
        });
        let mut prev = PrevState::default();
        prev.proc_ticks.insert("100:500".into(), serde_json::Value::from(100u64));
        let uids = HashMap::from([(1000u32, "nathan".to_owned())]);
        let (pstats, ticks) = top_procs_from_table(&tbl, &prev, 2.0, 100 * 1024 * 1024, &uids);
        assert_eq!(pstats.total, 1);
        assert_eq!(pstats.threads, 4);
        assert_eq!(pstats.list.len(), 1);
        assert_eq!(pstats.list[0].pid, 100);
        assert_eq!(pstats.list[0].cpu, Some(100.0));
        assert!(ticks.contains_key("100:500"));
        assert!(!ticks.contains_key("2:0"));

        let pmon = "\
# gpu         pid  type     sm    mem    enc    dec     fb    command
# Idx           #   C/G      %      %      %      %     MB    name
    0        4121     C     88     41      -      -   2048    python
    0        1873     G      3      1      -      -    360    Hyprland
    1        3304   C+G      1      0      -      2    140    chromium --flag
";
        let gp = parse_gpu_pmon(pmon);
        assert_eq!(gp.len(), 3);
        assert_eq!(gp[0].kind, "C");
        assert_eq!(gp[0].sm, Some(88.0));
        assert_eq!(gp[0].vram, Some(2048 * 1_048_576));
        assert_eq!(gp[2].gpu, 1);
        assert_eq!(gp[2].kind, "C+G");
        assert_eq!(gp[2].dec, Some(2.0));

        // F15 valid_net_device
        assert_eq!(valid_net_device("wlan0"), "wlan0");
        assert_eq!(valid_net_device("enp7s0"), "enp7s0");
        assert_eq!(valid_net_device("br-lan"), "br-lan");
        assert_eq!(valid_net_device("../etc"), "");
        assert_eq!(valid_net_device("-c"), "");
        assert_eq!(valid_net_device("a234567890123456"), "");

        // F16 parse_external_ip_trace
        assert_eq!(parse_external_ip_trace("fl=1\nip=203.0.113.8\n"), Some("203.0.113.8".into()));
        assert_eq!(parse_external_ip_trace("ip=2001:db8::1\n"), Some("2001:db8::1".into()));
        assert_eq!(parse_external_ip_trace("ip=$(touch /tmp/x)\n"), None);
        assert_eq!(parse_external_ip_trace("ip=1.2.3.999\n"), None);
        assert_eq!(parse_external_ip_trace("ip=:::1\n"), None);
        assert_eq!(parse_external_ip_trace("fl=1\n"), None);

        // F17 external_ip_cache_fresh
        assert!(external_ip_cache_fresh(1000, 1000));
        assert!(external_ip_cache_fresh(1000, 1000 + EXTERNAL_IP_TTL_MS - 1));
        assert!(!external_ip_cache_fresh(1000, 1000 + EXTERNAL_IP_TTL_MS));
        assert!(!external_ip_cache_fresh(2000, 1000));
    }

    #[tokio::test]
    async fn l1_and_l2_subprocess_terminate_grace() {
        // L2: honors SIGTERM cleanly
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let st = terminate_with_grace(&mut child, Duration::from_millis(500)).await.unwrap();
        assert_eq!(st.signal(), Some(nix::sys::signal::Signal::SIGTERM as i32));

        // L1: ignores SIGTERM -> escalated to SIGKILL within < 2s
        let start = std::time::Instant::now();
        let mut stubborn = Command::new("python3")
            .args(["-c", "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); print('r', flush=True); time.sleep(30)"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Wait until the python script has installed its SIGTERM handler
        if let Some(mut out) = stubborn.stdout.take() {
            use tokio::io::AsyncReadExt;
            let mut b = [0u8; 2];
            let _ = tokio::time::timeout(Duration::from_secs(2), out.read(&mut b)).await;
        }
        let st = terminate_with_grace(&mut stubborn, Duration::from_millis(200)).await.unwrap();
        assert_eq!(st.signal(), Some(nix::sys::signal::Signal::SIGKILL as i32));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
