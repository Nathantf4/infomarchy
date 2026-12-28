//! Per-session resource attribution across the process tree
//! (`processTreeSample`, CPU% from tick deltas vs `prev.agents`, RSS sum,
//! process count, GPU memory from `nvidia-smi` compute apps).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::Duration;

use infomarchy_core::session::SessionResources;

use crate::proc_table::ProcTable;
use crate::sessions::procfs::{
    child_pids, parse_proc_stat, read_regular_file_limited, system_page_size, which,
};
use crate::util;

/// Previous CPU ticks per `pid:startTicks` key (persisted as `prev.agents`).
#[derive(Debug, Default, Clone)]
pub struct ResourceState {
    pub prev_ticks: HashMap<String, u64>,
    pub prev_ts: i64,
}

/// Raw process-tree resource sample before GPU aggregation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeSample {
    pub ticks_delta: u64,
    pub rss: u64,
    pub pids: Vec<i32>,
    pub raw_ticks: HashMap<String, u64>,
}

/// `resourceDelta(currentTicks, previousTicks, elapsedSec)` — % of one CPU core.
pub fn resource_delta(
    current_ticks: f64,
    previous_ticks: f64,
    elapsed_sec: f64,
    clk_tck: u64,
) -> Option<f64> {
    if !current_ticks.is_finite()
        || !previous_ticks.is_finite()
        || !elapsed_sec.is_finite()
        || current_ticks < previous_ticks
        || elapsed_sec < 1.0
    {
        return None;
    }
    let tck = clk_tck.max(1) as f64;
    Some(100.0 * ((current_ticks - previous_ticks) / tck) / elapsed_sec)
}

/// Walk the process tree rooted at `pid` (thread-aware via `task/<tid>/children`
/// merged with `ProcTable::children`), counting each PID exactly once.
pub fn process_tree_sample(
    pid: i32,
    procs: &ProcTable,
    state: &ResourceState,
    now: i64,
    proc_root: &Path,
) -> TreeSample {
    let clk_tck = procs.clk_tck.max(1);
    let page_size = system_page_size();
    let dt = if state.prev_ts > 0 && now >= state.prev_ts {
        (now - state.prev_ts) as f64 / 1000.0
    } else {
        0.0
    };

    let mut queue = VecDeque::new();
    let mut seen = HashSet::new();
    let mut pids = Vec::new();
    let mut raw_ticks = HashMap::new();
    let mut ticks_delta: u64 = 0;
    let mut rss: u64 = 0;

    if pid > 0 {
        queue.push_back(pid);
    }

    while let Some(candidate) = queue.pop_front() {
        if candidate <= 0 || !seen.insert(candidate) {
            continue;
        }
        pids.push(candidate);

        let stat_info = if let Some(p) = procs.get(candidate) {
            Some((p.cpu_ticks, p.start_ticks, p.rss))
        } else {
            let stat_path = proc_root.join(candidate.to_string()).join("stat");
            read_regular_file_limited(&stat_path, 64 * 1024)
                .and_then(|s| parse_proc_stat(&s))
                .map(|s| {
                    (
                        s.cpu_ticks,
                        s.start_ticks,
                        s.rss_pages.saturating_mul(page_size),
                    )
                })
        };

        if let Some((value, start_ticks, _)) = stat_info {
            let key = format!("{candidate}:{start_ticks}");
            raw_ticks.insert(key.clone(), value);
            let started_ms =
                procs.boot_time_ms.saturating_add(((start_ticks * 1000) / clk_tck) as i64);
            let launched_in_interval = dt >= 1.0 && started_ms >= now - (dt * 1000.0) as i64;
            let baseline = state
                .prev_ticks
                .get(&key)
                .copied()
                .unwrap_or(if launched_in_interval { 0 } else { value });
            ticks_delta = ticks_delta.saturating_add(value.saturating_sub(baseline));
        }

        // Prefer `/proc/<pid>/statm` when present (matches collector.ts and K4 fixture),
        // falling back to the RSS already captured in `ProcTable`.
        let statm_path = proc_root.join(candidate.to_string()).join("statm");
        let proc_rss = read_regular_file_limited(&statm_path, 4096)
            .and_then(|s| s.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()))
            .map(|pages| pages.saturating_mul(4096))
            .unwrap_or_else(|| stat_info.map(|(_, _, r)| r).unwrap_or(0));
        rss = rss.saturating_add(proc_rss);

        let mut kids = child_pids(candidate, proc_root);
        if let Some(table_kids) = procs.children.get(&candidate) {
            for &k in table_kids {
                if k > 0 && !kids.contains(&k) {
                    kids.push(k);
                }
            }
        }
        for k in kids {
            if !seen.contains(&k) {
                queue.push_back(k);
            }
        }
    }

    TreeSample {
        ticks_delta,
        rss,
        pids,
        raw_ticks,
    }
}

/// Parse `nvidia-smi --query-compute-apps=pid,used_gpu_memory --format=csv,noheader,nounits`.
pub fn parse_gpu_compute_apps(output: &str) -> HashMap<i32, u64> {
    let mut result: HashMap<i32, u64> = HashMap::new();
    for line in output.lines() {
        let mut parts = line.split(',').map(str::trim);
        let Some(raw_pid) = parts.next() else { continue };
        let Some(raw_mib) = parts.next() else { continue };
        let Ok(pid) = raw_pid.parse::<i32>() else { continue };
        let Ok(mib) = raw_mib.parse::<f64>() else { continue };
        if pid > 0 && mib.is_finite() && mib >= 0.0 {
            let bytes = (mib * 1_048_576.0).round() as u64;
            *result.entry(pid).or_insert(0) += bytes;
        }
    }
    result
}

/// Query compute-app GPU memory per PID via `nvidia-smi` (1000 ms deadline).
pub async fn gpu_memory_by_pid() -> HashMap<i32, u64> {
    if which("nvidia-smi").is_none() {
        return HashMap::new();
    }
    match util::run_cmd(
        &[
            "nvidia-smi",
            "--query-compute-apps=pid,used_gpu_memory",
            "--format=csv,noheader,nounits",
        ],
        Duration::from_millis(1000),
    )
    .await
    {
        Ok(out) => parse_gpu_compute_apps(&out),
        Err(_) => HashMap::new(),
    }
}

/// Sample a session's process tree, returning both [`SessionResources`] and [`TreeSample`].
pub fn sample_tree_with_gpu(
    pid: i32,
    procs: &ProcTable,
    state: &ResourceState,
    now: i64,
    gpu_by_pid: &HashMap<i32, u64>,
    proc_root: &Path,
) -> (SessionResources, TreeSample) {
    let sample = process_tree_sample(pid, procs, state, now, proc_root);
    let dt = if state.prev_ts > 0 && now >= state.prev_ts {
        (now - state.prev_ts) as f64 / 1000.0
    } else {
        0.0
    };
    let cpu_pct = resource_delta(sample.ticks_delta as f64, 0.0, dt, procs.clk_tck).unwrap_or(0.0);
    let gpu_total: u64 = sample
        .pids
        .iter()
        .filter_map(|child| gpu_by_pid.get(child))
        .copied()
        .sum();
    let res = SessionResources {
        cpu_pct,
        rss: sample.rss,
        processes: sample.pids.len() as u32,
        gpu_memory: (gpu_total > 0).then_some(gpu_total),
    };
    (res, sample)
}

/// Sample a session's process tree (no GPU map).
pub fn sample_tree(
    pid: i32,
    procs: &ProcTable,
    state: &ResourceState,
    now: i64,
) -> SessionResources {
    let empty = HashMap::new();
    sample_tree_with_gpu(pid, procs, state, now, &empty, Path::new("/proc")).0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc_table::Proc;

    #[test]
    fn thread_spawned_descendants_contribute_rss_once_k4() {
        let tmp = tempfile::tempdir().unwrap();
        let make_proc = |pid: i32, tids: &[(i32, &str)], rss_pages: u64| {
            for &(tid, kids) in tids {
                let dir = tmp.path().join(format!("{pid}/task/{tid}"));
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("children"), kids).unwrap();
            }
            std::fs::write(tmp.path().join(format!("{pid}/statm")), format!("100 {rss_pages}")).unwrap();
        };
        make_proc(10, &[(10, ""), (11, "20 30")], 1);
        make_proc(20, &[(20, "30")], 2);
        make_proc(30, &[(30, "")], 3);

        let procs = ProcTable::default();
        let state = ResourceState::default();
        let mut tree = process_tree_sample(10, &procs, &state, 10_000, tmp.path());
        tree.pids.sort_unstable();
        assert_eq!(tree.pids, vec![10, 20, 30]);
        assert_eq!(tree.rss, 6 * 4096);
    }

    #[test]
    fn cpu_tick_delta_and_gpu_attribution() {
        let mut procs = ProcTable {
            clk_tck: 100,
            boot_time_ms: 1_000_000,
            ..Default::default()
        };
        procs.procs.insert(
            100,
            Proc { pid: 100, ppid: 1, start_ticks: 500, cpu_ticks: 250, rss: 4096 * 10, ..Default::default() },
        );
        procs.procs.insert(
            101,
            Proc { pid: 101, ppid: 100, start_ticks: 600, cpu_ticks: 150, rss: 4096 * 20, ..Default::default() },
        );
        procs.index_children();

        let state = ResourceState {
            prev_ticks: HashMap::from([("100:500".into(), 200), ("101:600".into(), 100)]),
            prev_ts: 2_000_000,
        };
        let gpu = parse_gpu_compute_apps("101, 512\nbad, line\n999, 1024\n");
        let (res, sample) = sample_tree_with_gpu(100, &procs, &state, 2_002_000, &gpu, Path::new("/nonexistent"));
        // 50 + 50 ticks over 2 s at 100 Hz = 50% of one core.
        assert!((res.cpu_pct - 50.0).abs() < 1e-6);
        assert_eq!(res.rss, 30 * 4096);
        assert_eq!(res.processes, 2);
        assert_eq!(res.gpu_memory, Some(512 * 1_048_576));
        assert_eq!(sample.raw_ticks["100:500"], 250);
        assert_eq!(sample.raw_ticks["101:600"], 150);
    }
}
