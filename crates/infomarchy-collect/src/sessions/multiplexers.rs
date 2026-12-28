//! tmux (`parseTmuxPanes`, `parseTmuxClients`, per-server sockets), Herdr
//! (`herdrSocketFromEnvironment`, client windows), Boomux (`boomuxClientShellId`,
//! `boomuxWindowFor`), and `sessionHostsFromEnvironment` → `Vec<SessionHost>`.
//! Strictly whitelisted environment variables only.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use infomarchy_core::redact::ui_string;
use infomarchy_core::session::HostKind;
use infomarchy_core::SessionHost;
use regex::Regex;

use crate::proc_table::ProcTable;
use crate::sessions::procfs::{
    MAX_COLLECTION_ITEMS, env_value, multiplexer_environ_from, which,
};
use crate::sessions::providers::provider_of;
use crate::sessions::windows::{HyprClient, client_for_pid};
use crate::util;

static CONTEXT_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9%][A-Za-z0-9_.:%-]{0,127}$").expect("static regex"));
static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("static regex"));
static HERDR_BIN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)herdr$").expect("static regex"));
static BOOMUX_BIN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)boomux$").expect("static regex"));
static BOOMUX_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{7,63}$").expect("static regex"));
static TMUX_ARG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)tmux$|^tmux: server$").expect("static regex"));

pub fn context_id(value: &str) -> String {
    let id = value.trim();
    if CONTEXT_ID_RE.is_match(id) {
        id.to_owned()
    } else {
        String::new()
    }
}

pub fn context_value(value: &str, limit: usize) -> String {
    let clean = ui_string(value, limit);
    WHITESPACE_RE.replace_all(&clean, " ").trim().to_owned()
}

fn non_empty_opt(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

/// Validated `HERDR_SOCKET_PATH` (absolute, `<= 256`, ends with `.sock`, no control/space chars).
pub fn herdr_socket_from_environment(env: &[(String, String)]) -> String {
    let socket = env_value(env, "HERDR_SOCKET_PATH");
    if !socket.is_empty()
        && socket.len() <= 256
        && socket.starts_with('/')
        && socket.ends_with(".sock")
        && !socket
            .chars()
            .any(|c| (c as u32) <= 0x1f || (c as u32) == 0x7f || c.is_whitespace())
    {
        socket.to_owned()
    } else {
        String::new()
    }
}

/// Validated tmux server socket path from `TMUX` (first comma field, absolute, `<= 256`, no control chars).
pub fn tmux_socket_from_environment(env: &[(String, String)]) -> String {
    let socket = env_value(env, "TMUX").split(',').next().unwrap_or("");
    if !socket.is_empty()
        && socket.len() <= 256
        && socket.starts_with('/')
        && !socket
            .chars()
            .any(|c| (c as u32) <= 0x1f || (c as u32) == 0x7f)
    {
        socket.to_owned()
    } else {
        String::new()
    }
}

/// Hosts implied by a process environment (whitelisted vars only), in exact order:
/// Herdr, Boomux, tmux.
pub fn session_hosts_from_environment(env: &[(String, String)]) -> Vec<SessionHost> {
    let mut hosts = Vec::new();

    let herdr_pane = context_id(env_value(env, "HERDR_PANE_ID"));
    let herdr_ws = context_id(env_value(env, "HERDR_WORKSPACE_ID"));
    let herdr_tab = context_id(env_value(env, "HERDR_TAB_ID"));
    if env_value(env, "HERDR_ENV") == "1"
        && (!herdr_pane.is_empty() || !herdr_ws.is_empty() || !herdr_tab.is_empty())
    {
        let parts: Vec<&str> = [herdr_ws.as_str(), herdr_tab.as_str(), herdr_pane.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        let socket = herdr_socket_from_environment(env);
        hosts.push(SessionHost {
            kind: HostKind::Herdr,
            label: format!("Herdr {}", parts.join(" / ")),
            workspace_id: non_empty_opt(herdr_ws),
            tab_id: non_empty_opt(herdr_tab),
            pane_id: non_empty_opt(herdr_pane),
            socket: non_empty_opt(socket),
            ..Default::default()
        });
    }

    let boomux_shell_id = context_id(env_value(env, "BOOMUX_SHELL_ID"));
    if !boomux_shell_id.is_empty() {
        let workspace = context_value(env_value(env, "BOOMUX_WORKSPACE"), 64);
        let shell = context_value(env_value(env, "BOOMUX_SHELL_NAME"), 64);
        let workspace_id = context_id(env_value(env, "BOOMUX_WORKSPACE_ID"));
        let run_id = context_id(env_value(env, "BOOMUX_RUN_ID"));
        let friendly: Vec<&str> = [workspace.as_str(), shell.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        let label = if !friendly.is_empty() {
            format!("Boomux {}", friendly.join(" / "))
        } else {
            let short: String = boomux_shell_id.chars().take(8).collect();
            format!("Boomux shell {short}")
        };
        hosts.push(SessionHost {
            kind: HostKind::Boomux,
            label,
            workspace: non_empty_opt(workspace),
            workspace_id: non_empty_opt(workspace_id),
            shell: non_empty_opt(shell),
            shell_id: Some(boomux_shell_id),
            run_id: non_empty_opt(run_id),
            ..Default::default()
        });
    }

    let tmux_pane = context_id(env_value(env, "TMUX_PANE"));
    if !env_value(env, "TMUX").is_empty() || !tmux_pane.is_empty() {
        hosts.push(SessionHost {
            kind: HostKind::Tmux,
            label: "tmux".to_owned(),
            pane_id: non_empty_opt(tmux_pane),
            ..Default::default()
        });
    }

    hosts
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

/// One tmux attached client row (`TmuxClient`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TmuxClient {
    pub pid: i32,
    pub session: String,
    pub server: String,
    pub pane_id: String,
}

/// Raw output fetched from tmux servers before window resolution.
#[derive(Debug, Default)]
pub struct RawTmuxInventory {
    pub panes: Vec<TmuxPane>,
    pub clients: Vec<TmuxClient>,
}

/// Resolved tmux inventory with client Hyprland windows keyed by pane and session.
#[derive(Debug, Default)]
pub struct TmuxState {
    pub panes: Vec<TmuxPane>,
    pub windows: HashMap<String, HyprClient>,
}

/// Parse `tmux list-panes -a -F ...` output (bounded at 256 lines).
pub fn parse_tmux_panes(text: &str, server: &str) -> Vec<TmuxPane> {
    let mut result = Vec::new();
    for line in text.split('\n').take(MAX_COLLECTION_ITEMS) {
        let mut parts = line.split('\t');
        let raw_pid = parts.next().unwrap_or("");
        let raw_pane_id = parts.next().unwrap_or("");
        let raw_session = parts.next().unwrap_or("");
        let raw_window = parts.next().unwrap_or("");
        let raw_pane = parts.next().unwrap_or("");
        let raw_cwd = parts.next().unwrap_or("");
        let raw_active = parts.next().unwrap_or("");

        let Ok(pid) = raw_pid.parse::<i32>() else {
            continue;
        };
        let pane_id = context_id(raw_pane_id);
        let session = context_value(raw_session, 64);
        if pid < 2 || pane_id.is_empty() || session.is_empty() {
            continue;
        }
        result.push(TmuxPane {
            pid,
            pane_id,
            session,
            window: context_value(raw_window, 16),
            pane: context_value(raw_pane, 16),
            cwd: context_value(raw_cwd, 256),
            active: raw_active == "1",
            server: server.to_owned(),
        });
    }
    result
}

/// Parse `tmux list-clients -F ...` output (2-column or 3-column with pane id).
pub fn parse_tmux_clients(text: &str, server: &str) -> Vec<TmuxClient> {
    let mut result = Vec::new();
    for line in text.split('\n').take(MAX_COLLECTION_ITEMS) {
        let mut parts = line.split('\t');
        let raw_pid = parts.next().unwrap_or("");
        let raw_session = parts.next().unwrap_or("");
        let raw_pane = parts.next().unwrap_or("");

        let Ok(pid) = raw_pid.parse::<i32>() else {
            continue;
        };
        let session = context_value(raw_session, 64);
        if pid <= 1 || session.is_empty() {
            continue;
        }
        result.push(TmuxClient {
            pid,
            session,
            server: server.to_owned(),
            pane_id: context_id(raw_pane),
        });
    }
    result
}

/// Find the tmux pane matching the nearest ancestor PID, or exact `pane_id`.
pub fn tmux_pane_for_ancestors<'a>(
    ancestors: &[i32],
    panes: &'a [TmuxPane],
    pane_id: &str,
    server: &str,
) -> Option<&'a TmuxPane> {
    let candidates: Vec<&TmuxPane> = if server.is_empty() {
        panes.iter().collect()
    } else {
        panes.iter().filter(|p| p.server == server).collect()
    };
    let by_pid: HashMap<i32, &TmuxPane> = candidates.iter().map(|&p| (p.pid, p)).collect();
    for &pid in ancestors {
        if let Some(&pane) = by_pid.get(&pid) {
            return Some(pane);
        }
    }
    if !pane_id.is_empty() {
        return candidates.into_iter().find(|p| p.pane_id == pane_id);
    }
    None
}

/// Query tmux panes and clients across sockets of non-headless agents.
/// NEVER reads environ of headless agents.
pub async fn fetch_tmux_inventory(procs: &ProcTable, proc_root: &Path) -> RawTmuxInventory {
    let tmux_running = procs
        .procs
        .values()
        .any(|p| p.cmd.iter().any(|a| TMUX_ARG_RE.is_match(a)));
    if !tmux_running || which("tmux").is_none() {
        return RawTmuxInventory::default();
    }

    let mut sockets = Vec::new();
    let mut seen = HashSet::new();
    for pid in procs.pids() {
        let Some(p) = procs.get(pid) else { continue };
        let Some(prov) = provider_of(&p.cmd) else { continue };
        if is_headless(prov, &p.cmd) {
            continue;
        }
        let env = multiplexer_environ_from(pid, proc_root);
        let sock = tmux_socket_from_environment(&env);
        if !sock.is_empty() && seen.insert(sock.clone()) {
            sockets.push(sock);
            if sockets.len() >= 8 {
                break;
            }
        }
    }
    if sockets.is_empty() {
        sockets.push(String::new());
    }

    let format_pane = "#{pane_pid}\t#{pane_id}\t#{session_name}\t#{window_index}\t#{pane_index}\t#{pane_current_path}\t#{pane_active}";
    let format_client = "#{client_pid}\t#{session_name}\t#{pane_id}";

    let mut inv = RawTmuxInventory::default();
    for sock in &sockets {
        let pane_args: Vec<&str> = if sock.is_empty() {
            vec!["tmux", "list-panes", "-a", "-F", format_pane]
        } else {
            vec!["tmux", "-S", sock.as_str(), "list-panes", "-a", "-F", format_pane]
        };
        let client_args: Vec<&str> = if sock.is_empty() {
            vec!["tmux", "list-clients", "-F", format_client]
        } else {
            vec!["tmux", "-S", sock.as_str(), "list-clients", "-F", format_client]
        };
        let (pane_out, client_out) = tokio::join!(
            util::run_cmd(&pane_args, Duration::from_millis(650)),
            util::run_cmd(&client_args, Duration::from_millis(650)),
        );
        if let Ok(text) = pane_out {
            inv.panes.extend(parse_tmux_panes(&text, sock));
        }
        if let Ok(text) = client_out {
            inv.clients.extend(parse_tmux_clients(&text, sock));
        }
    }
    inv
}

/// Bind tmux client PIDs to their Hyprland terminal windows.
pub fn resolve_tmux_state(
    inv: RawTmuxInventory,
    hypr_clients: &[HyprClient],
    procs: &ProcTable,
    proc_root: &Path,
) -> TmuxState {
    let mut windows = HashMap::new();
    for client in &inv.clients {
        let Some(win) = client_for_pid(client.pid, hypr_clients, procs, "", proc_root) else {
            continue;
        };
        if !client.pane_id.is_empty() {
            let pane_key = format!("{}\0pane\0{}", client.server, client.pane_id);
            windows.entry(pane_key).or_insert_with(|| win.clone());
        }
        let sess_key = format!("{}\0{}", client.server, client.session);
        windows.entry(sess_key).or_insert_with(|| win.clone());
    }
    TmuxState {
        panes: inv.panes,
        windows,
    }
}

/// One live Herdr client process.
#[derive(Debug, Clone, PartialEq)]
pub struct HerdrClient {
    pub pid: i32,
    pub socket: String,
    pub window: Option<HyprClient>,
}

/// Identify Herdr client PIDs (excluding `server`, `api`, `status`, etc.), up to 32.
pub fn herdr_client_pids(commands: &HashMap<i32, Vec<String>>) -> Vec<i32> {
    let mut pids: Vec<i32> = commands.keys().copied().collect();
    pids.sort_unstable();
    let mut result = Vec::new();
    for pid in pids {
        let cmd = &commands[&pid];
        let head = cmd.first().map(String::as_str).unwrap_or("");
        if !HERDR_BIN_RE.is_match(head) {
            continue;
        }
        let sub = cmd.get(1).map(String::as_str).unwrap_or("");
        if matches!(
            sub,
            "server" | "api" | "status" | "update" | "completion" | "config" | "channel"
        ) {
            continue;
        }
        result.push(pid);
        if result.len() >= 32 {
            break;
        }
    }
    result
}

/// Match a Herdr host strictly to a client attached to the exact same socket (no fallback).
pub fn herdr_window_for<'a>(host: &SessionHost, clients: &'a [HerdrClient]) -> Option<&'a HyprClient> {
    let socket = host.socket.as_deref().unwrap_or("");
    if socket.is_empty() {
        return None;
    }
    clients
        .iter()
        .find(|c| c.window.is_some() && c.socket == socket)
        .and_then(|c| c.window.as_ref())
}

/// Collect live Herdr clients from the process table.
pub fn collect_herdr_clients(
    procs: &ProcTable,
    hypr_clients: &[HyprClient],
    proc_root: &Path,
) -> Vec<HerdrClient> {
    let cmds: HashMap<i32, Vec<String>> = procs
        .procs
        .iter()
        .map(|(&pid, p)| (pid, p.cmd.clone()))
        .collect();
    herdr_client_pids(&cmds)
        .into_iter()
        .map(|pid| {
            let env = multiplexer_environ_from(pid, proc_root);
            HerdrClient {
                pid,
                socket: herdr_socket_from_environment(&env),
                window: client_for_pid(pid, hypr_clients, procs, "", proc_root).cloned(),
            }
        })
        .collect()
}

/// One live Boomux client process.
#[derive(Debug, Clone, PartialEq)]
pub struct BoomuxClient {
    pub pid: i32,
    pub shell_id: String,
    pub window: Option<HyprClient>,
}

/// Extract the shell id from a Boomux client process (env or argv); rejects daemons and utilities.
pub fn boomux_client_shell_id(cmd: &[String], env: &[(String, String)]) -> String {
    let head = cmd.first().map(String::as_str).unwrap_or("");
    if !BOOMUX_BIN_RE.is_match(head) {
        return String::new();
    }
    let sub = cmd.get(1).map(String::as_str).unwrap_or("");
    if matches!(
        sub,
        "daemon"
            | "web"
            | "setup"
            | "doctor"
            | "update"
            | "capabilities"
            | "list"
            | "shells"
            | "node"
            | "integration"
            | "read"
            | "events"
    ) {
        return String::new();
    }
    let from_env = env_value(env, "BOOMUX_SHELL_ID");
    if BOOMUX_ID_RE.is_match(from_env) {
        return from_env.to_owned();
    }
    for i in 1..cmd.len() {
        if matches!(
            cmd[i - 1].as_str(),
            "open" | "attach" | "__attach" | "--shell-id" | "--shell"
        ) && BOOMUX_ID_RE.is_match(&cmd[i])
        {
            return cmd[i].clone();
        }
    }
    String::new()
}

/// Match a Boomux host to a Hyprland client: direct client, exact `boomux:shell:` title,
/// or unique shell-name title match (never guesses when ambiguous).
pub fn boomux_window_for<'a>(
    host: &SessionHost,
    clients: &'a [BoomuxClient],
    hypr_clients: &'a [HyprClient],
) -> Option<&'a HyprClient> {
    let shell_id = host.shell_id.as_deref().unwrap_or("");
    if !shell_id.is_empty()
        && let Some(direct) = clients
            .iter()
            .find(|c| c.shell_id == shell_id && c.window.is_some())
            .and_then(|c| c.window.as_ref())
    {
        return Some(direct);
    }
    if !shell_id.is_empty() {
        let marker = format!(":{shell_id}");
        let exact: Vec<&HyprClient> = hypr_clients
            .iter()
            .filter(|c| {
                c.title.starts_with("boomux:shell:")
                    && c.title.split(' ').next().is_some_and(|tok| tok.ends_with(&marker))
            })
            .collect();
        if exact.len() == 1 {
            return Some(exact[0]);
        }
    }
    let name = host.shell.as_deref().unwrap_or("").trim();
    if name.chars().count() < 3 {
        return None;
    }
    let pattern = format!(
        r"(^|[\s:·\-\[(]){}($|[\s:·\-\])])",
        regex::escape(name)
    );
    let Ok(re) = Regex::new(&pattern) else {
        return None;
    };
    let titled: Vec<&HyprClient> = hypr_clients
        .iter()
        .filter(|c| re.is_match(&c.title))
        .collect();
    if titled.len() == 1 {
        Some(titled[0])
    } else {
        None
    }
}

/// Collect live Boomux clients from the process table (up to 32).
pub fn collect_boomux_clients(
    procs: &ProcTable,
    hypr_clients: &[HyprClient],
    proc_root: &Path,
) -> Vec<BoomuxClient> {
    let mut result = Vec::new();
    for pid in procs.pids() {
        let Some(p) = procs.get(pid) else { continue };
        let head = p.cmd.first().map(String::as_str).unwrap_or("");
        if !BOOMUX_BIN_RE.is_match(head) {
            continue;
        }
        let env = multiplexer_environ_from(pid, proc_root);
        let shell_id = boomux_client_shell_id(&p.cmd, &env);
        if !shell_id.is_empty() {
            result.push(BoomuxClient {
                pid,
                shell_id,
                window: client_for_pid(pid, hypr_clients, procs, "", proc_root).cloned(),
            });
            if result.len() >= 32 {
                break;
            }
        }
    }
    result
}

pub(crate) fn is_headless(provider: &str, cmd: &[String]) -> bool {
    crate::data::headless_lanes::is_headless_agent(provider, cmd)
        || (provider == "codex" && cmd.iter().skip(1).any(|a| a == "exec"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::procfs::parse_whitelisted_environ;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn hosts_from_environment_b1_b2() {
        let raw = [
            "TOKEN=must-never-appear",
            "HERDR_ENV=1",
            "HERDR_WORKSPACE_ID=w1",
            "HERDR_TAB_ID=w1:t2",
            "HERDR_PANE_ID=w1:p3",
            "BOOMUX_WORKSPACE_ID=workspace-123",
            "BOOMUX_WORKSPACE=atlas",
            "BOOMUX_SHELL_ID=shell-456",
            "BOOMUX_SHELL_NAME=builder",
            "BOOMUX_RUN_ID=run-789",
            "TMUX=/tmp/tmux/default,1,0",
            "TMUX_PANE=%7",
        ]
        .join("\0")
            + "\0";
        let env = parse_whitelisted_environ(&raw, false);
        let hosts = session_hosts_from_environment(&env);
        let kinds: Vec<HostKind> = hosts.iter().map(|h| h.kind).collect();
        assert_eq!(kinds, vec![HostKind::Herdr, HostKind::Boomux, HostKind::Tmux]);
        assert_eq!(hosts[0].workspace_id.as_deref(), Some("w1"));
        assert_eq!(hosts[0].tab_id.as_deref(), Some("w1:t2"));
        assert_eq!(hosts[0].pane_id.as_deref(), Some("w1:p3"));
        assert_eq!(hosts[1].workspace.as_deref(), Some("atlas"));
        assert_eq!(hosts[1].shell.as_deref(), Some("builder"));
        assert_eq!(hosts[1].shell_id.as_deref(), Some("shell-456"));
        assert_eq!(hosts[1].run_id.as_deref(), Some("run-789"));
        assert_eq!(hosts[2].pane_id.as_deref(), Some("%7"));
        assert!(!serde_json::to_string(&hosts).unwrap().contains("must-never-appear"));

        let env_sock = parse_whitelisted_environ("TMUX=/tmp/tmux-1000/custom,1,0\0TOKEN=hidden\0", false);
        assert_eq!(tmux_socket_from_environment(&env_sock), "/tmp/tmux-1000/custom");
        let env_bad = parse_whitelisted_environ("TMUX=../../bad,1,0\0", false);
        assert_eq!(tmux_socket_from_environment(&env_bad), "");
    }

    #[test]
    fn tmux_panes_clients_and_ancestors_b3_b4_b5() {
        let panes = parse_tmux_panes("320\t%7\twork\t2\t1\t/home/user/project\t1\ninvalid\n", "");
        assert_eq!(
            panes,
            vec![TmuxPane {
                pid: 320,
                pane_id: "%7".into(),
                session: "work".into(),
                window: "2".into(),
                pane: "1".into(),
                cwd: "/home/user/project".into(),
                active: true,
                server: "".into(),
            }]
        );
        assert_eq!(
            parse_tmux_clients("410\twork\n", ""),
            vec![TmuxClient { pid: 410, session: "work".into(), server: "".into(), pane_id: "".into() }]
        );
        assert_eq!(
            parse_tmux_clients("410\twork\t%7\n411\twork\t%9\n", ""),
            vec![
                TmuxClient { pid: 410, session: "work".into(), server: "".into(), pane_id: "%7".into() },
                TmuxClient { pid: 411, session: "work".into(), server: "".into(), pane_id: "%9".into() },
            ]
        );
        assert_eq!(
            tmux_pane_for_ancestors(&[900, 500, 320, 1], &panes, "", "").map(|p| p.pane_id.as_str()),
            Some("%7")
        );
        assert_eq!(
            tmux_pane_for_ancestors(&[900], &panes, "%7", "").map(|p| p.session.as_str()),
            Some("work")
        );
        assert_eq!(tmux_pane_for_ancestors(&[900], &panes, "%8", ""), None);
    }

    #[test]
    fn herdr_clients_socket_and_window_b6_b7_b8() {
        let commands = HashMap::from([
            (10, v(&["/usr/bin/herdr", "server"])),
            (11, v(&["herdr"])),
            (12, v(&["/usr/bin/herdr", "--session", "work"])),
            (13, v(&["herdr", "api", "snapshot"])),
            (14, v(&["kitty"])),
        ]);
        assert_eq!(herdr_client_pids(&commands), vec![11, 12]);

        let e1 = parse_whitelisted_environ("HERDR_ENV=1\0HERDR_SOCKET_PATH=/home/u/.config/herdr/herdr.sock\0", false);
        assert_eq!(herdr_socket_from_environment(&e1), "/home/u/.config/herdr/herdr.sock");
        let e2 = parse_whitelisted_environ("HERDR_SOCKET_PATH=relative.sock\0", false);
        assert_eq!(herdr_socket_from_environment(&e2), "");
        let e3 = parse_whitelisted_environ("HERDR_SOCKET_PATH=/tmp/x.sock;rm -rf\0", false);
        assert_eq!(herdr_socket_from_environment(&e3), "");
        assert_eq!(herdr_socket_from_environment(&[]), "");

        let a = HyprClient { address: "0xa".into(), ..Default::default() };
        let b = HyprClient { address: "0xb".into(), ..Default::default() };
        let clients = vec![
            HerdrClient { pid: 1, socket: "/s/one.sock".into(), window: Some(a) },
            HerdrClient { pid: 2, socket: "/s/two.sock".into(), window: Some(b.clone()) },
            HerdrClient { pid: 3, socket: "/s/three.sock".into(), window: None },
        ];
        let h_two = SessionHost { kind: HostKind::Herdr, socket: Some("/s/two.sock".into()), ..Default::default() };
        let h_nine = SessionHost { kind: HostKind::Herdr, socket: Some("/s/nine.sock".into()), ..Default::default() };
        let h_none = SessionHost { kind: HostKind::Herdr, ..Default::default() };
        assert_eq!(herdr_window_for(&h_two, &clients), Some(&b));
        assert_eq!(herdr_window_for(&h_nine, &clients), None);
        assert_eq!(herdr_window_for(&h_none, &clients), None);
        assert_eq!(herdr_window_for(&h_none, &clients[2..]), None);
    }

    #[test]
    fn boomux_client_and_window_b10_b11() {
        let env_id = parse_whitelisted_environ("BOOMUX_SHELL_ID=abcdef12-3456\0", false);
        assert_eq!(boomux_client_shell_id(&v(&["/home/u/.local/bin/boomux", "daemon", "run"]), &env_id), "");
        assert_eq!(boomux_client_shell_id(&v(&["boomux", "attach", "shell-0123456789"]), &[]), "shell-0123456789");
        assert_eq!(
            boomux_client_shell_id(
                &v(&["/home/u/.local/bin/boomux", "__attach", "8fbfe2fa-742b-4568-b91b-c5ac16497246", "--restart-exited"]),
                &[]
            ),
            "8fbfe2fa-742b-4568-b91b-c5ac16497246"
        );
        assert_eq!(boomux_client_shell_id(&v(&["boomux", "open", "sh-1"]), &[]), "");
        let env_uuid = parse_whitelisted_environ("BOOMUX_SHELL_ID=0f9c1d2e-aaaa-bbbb-cccc-000000000001\0", false);
        assert_eq!(boomux_client_shell_id(&v(&["boomux"]), &env_uuid), "0f9c1d2e-aaaa-bbbb-cccc-000000000001");
        assert_eq!(boomux_client_shell_id(&v(&["kitty"]), &env_uuid), "");

        let win = HyprClient { address: "0x1".into(), title: "reviewer".into(), ..Default::default() };
        let other = HyprClient { address: "0x2".into(), title: "boomux · reviewer".into(), ..Default::default() };
        let host = SessionHost {
            kind: HostKind::Boomux,
            shell_id: Some("0f9c1d2e-aaaa-bbbb-cccc-000000000001".into()),
            shell: Some("reviewer".into()),
            ..Default::default()
        };
        assert_eq!(
            boomux_window_for(&host, &[BoomuxClient { pid: 1, shell_id: host.shell_id.clone().unwrap(), window: Some(win.clone()) }], &[]),
            Some(&win)
        );
        let real = HyprClient {
            address: "0x9".into(),
            title: format!("boomux:shell:0a051598-223e-433a-83d2-fd836e36461b:{} | infomarchy-test - reviewer", host.shell_id.as_deref().unwrap()),
            ..Default::default()
        };
        let decoy = HyprClient {
            address: "0x8".into(),
            title: "boomux:shell:0a051598-223e-433a-83d2-fd836e36461b:other-shell-id-0001 | ws - reviewer".into(),
            ..Default::default()
        };
        assert_eq!(boomux_window_for(&host, &[], &[real.clone(), decoy]), Some(&real));
        let vim = HyprClient { address: "0x3".into(), title: "vim notes".into(), ..Default::default() };
        assert_eq!(boomux_window_for(&host, &[], &[other.clone(), vim]), Some(&other));
        let ambig = HyprClient { address: "0x4".into(), title: "reviewer - kitty".into(), ..Default::default() };
        assert_eq!(boomux_window_for(&host, &[], &[other.clone(), ambig]), None);
        let short = SessionHost { kind: HostKind::Boomux, shell: Some("ab".into()), ..Default::default() };
        assert_eq!(boomux_window_for(&short, &[], &[other]), None);
        assert_eq!(boomux_window_for(&host, &[], &[]), None);
    }
}
