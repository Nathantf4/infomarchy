//! /proc scanning (`scanProcs`) and per-process readers. Implements
//! `ProcTable::scan` (call `crate::proc_table::ProcTable::index_children`
//! after filling). Only documented multiplexer env vars may be read from
//! `/proc/<pid>/environ` (`HERDR_*`, `BOOMUX_*`, `TMUX`, `TMUX_PANE`) and
//! never for headless agents.

use crate::proc_table::ProcTable;

/// Fill a [`ProcTable`] from `/proc`. Group A replaces the stub in
/// `ProcTable::scan` with a call to this.
pub fn scan_proc_table() -> std::io::Result<ProcTable> {
    ProcTable::scan()
}

/// Read only whitelisted multiplexer identity variables from a process env.
/// Returns `(key, value)` pairs; never returns other variables.
pub fn multiplexer_environ(pid: i32) -> Vec<(String, String)> {
    let _ = pid;
    Vec::new()
}
