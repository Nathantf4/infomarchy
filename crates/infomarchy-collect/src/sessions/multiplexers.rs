//! tmux (`parseTmuxPanes`, clients, per-server sockets), herdr
//! (`herdrSocketFromEnvironment`, client windows), boomux, and
//! `sessionHostsFromEnvironment` → `Vec<SessionHost>`.

use infomarchy_core::SessionHost;

/// Hosts implied by a process environment (whitelisted vars only).
pub fn session_hosts_from_environment(env: &[(String, String)]) -> Vec<SessionHost> {
    let _ = env;
    Vec::new()
}

/// One tmux pane row (`TmuxPane`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TmuxPane {
    pub pid: i32,
    pub pane_id: String,
    pub session: String,
    pub window: String,
    pub pane: String,
    pub cwd: String,
    pub active: bool,
    pub server: String,
}

/// Parse `tmux list-panes -a -F ...` output.
pub fn parse_tmux_panes(text: &str, server: &str) -> Vec<TmuxPane> {
    let _ = (text, server);
    Vec::new()
}
