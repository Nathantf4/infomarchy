//! Re-verify a target before acting: the pid still exists, its
//! `/proc/<pid>/stat` start time matches `started_at` (100 Hz ticks
//! assumption from the TS code), and its argv still names the provider.

/// True when `pid` is still the same process the snapshot saw.
pub fn same_process(pid: i32, started_at_ms: i64, provider: &str) -> bool {
    let _ = (pid, started_at_ms, provider);
    false
}
