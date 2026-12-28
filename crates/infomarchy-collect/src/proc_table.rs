//! One `/proc` pass per tick, shared by sessions (Group A) and machine/procs
//! (Group B). Struct shape is a **frozen interface** (architect); the body of
//! [`ProcTable::scan`] is owned by **Group A**.

use std::collections::HashMap;

/// One process (`Proc` in collector.ts plus the fields the BTOP table needs).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    /// `/proc/<pid>/comm`.
    pub comm: String,
    /// argv (`/proc/<pid>/cmdline` split on NUL).
    pub cmd: Vec<String>,
    /// Start time in clock ticks since boot (`stat` field 22). With the pid it
    /// forms the identity used to re-verify a target before acting.
    pub start_ticks: u64,
    /// Absolute cwd (`/proc/<pid>/cwd`), empty if unreadable.
    pub cwd: String,
    /// `stat` state char (R, S, D, Z, ...).
    pub state: char,
    pub uid: u32,
    pub threads: u32,
    /// utime + stime, clock ticks.
    pub cpu_ticks: u64,
    /// RSS bytes.
    pub rss: u64,
    /// TTY nr (0 = none).
    pub tty_nr: i32,
}

/// Snapshot of all processes at one instant.
#[derive(Debug, Clone, Default)]
pub struct ProcTable {
    pub procs: HashMap<i32, Proc>,
    /// Children by parent pid.
    pub children: HashMap<i32, Vec<i32>>,
    /// Total threads across processes.
    pub total_threads: u32,
    /// `sysconf(_SC_CLK_TCK)` (100 on Linux).
    pub clk_tck: u64,
    /// System uptime seconds at scan time.
    pub uptime_secs: f64,
    /// Boot time (epoch ms) — converts `start_ticks` to `startedAt`.
    pub boot_time_ms: i64,
}

impl ProcTable {
    /// Scan `/proc`. **Group A** implements this (procfs crate; never read
    /// `/proc/<pid>/environ` here — environment is read only for the
    /// documented multiplexer variables, and never for headless agents).
    pub fn scan() -> std::io::Result<Self> {
        Ok(Self { clk_tck: 100, ..Default::default() })
    }

    pub fn get(&self, pid: i32) -> Option<&Proc> {
        self.procs.get(&pid)
    }

    /// All pids (sorted ascending).
    pub fn pids(&self) -> Vec<i32> {
        let mut v: Vec<i32> = self.procs.keys().copied().collect();
        v.sort_unstable();
        v
    }

    /// Descendants of `pid` (breadth-first, excluding `pid`).
    pub fn descendants(&self, pid: i32) -> Vec<i32> {
        let mut out = Vec::new();
        let mut queue = vec![pid];
        while let Some(p) = queue.pop() {
            if let Some(kids) = self.children.get(&p) {
                for &k in kids {
                    if k != pid && !out.contains(&k) {
                        out.push(k);
                        queue.push(k);
                    }
                }
            }
        }
        out
    }

    /// `startedAt` (epoch ms) of a process.
    pub fn started_at_ms(&self, p: &Proc) -> i64 {
        let tck = self.clk_tck.max(1);
        self.boot_time_ms + (p.start_ticks * 1000 / tck) as i64
    }

    /// Build the `children` index from `procs` (call after filling `procs`).
    pub fn index_children(&mut self) {
        self.children.clear();
        for p in self.procs.values() {
            self.children.entry(p.ppid).or_default().push(p.pid);
        }
        for v in self.children.values_mut() {
            v.sort_unstable();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descendants_walk() {
        let mut t = ProcTable::default();
        for (pid, ppid) in [(1, 0), (2, 1), (3, 2), (4, 1), (5, 9)] {
            t.procs.insert(pid, Proc { pid, ppid, ..Default::default() });
        }
        t.index_children();
        let mut d = t.descendants(1);
        d.sort();
        assert_eq!(d, vec![2, 3, 4]);
    }
}
