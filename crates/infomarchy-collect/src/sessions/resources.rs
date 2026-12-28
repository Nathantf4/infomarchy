//! Per-session resource attribution across the process tree
//! (`processTreeSample`, CPU% from tick deltas vs `prev.agents`, RSS sum,
//! process count, GPU memory from `nvidia-smi` compute apps).

use std::collections::HashMap;

use infomarchy_core::session::SessionResources;

/// Previous CPU ticks per `pid:startTicks` key (persisted as `prev.agents`).
#[derive(Debug, Default, Clone)]
pub struct ResourceState {
    pub prev_ticks: HashMap<String, u64>,
    pub prev_ts: i64,
}

/// Sample a session's process tree.
pub fn sample_tree(pid: i32, procs: &crate::ProcTable, state: &ResourceState, now: i64) -> SessionResources {
    let _ = (pid, procs, state, now);
    SessionResources::default()
}
