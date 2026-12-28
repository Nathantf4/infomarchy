//! Focus a session's host: Hyprland window, tmux (`select-window`/
//! `select-pane`/`switch-client` on the right server socket), Herdr (session
//! socket, one request per connection sequentially, JSON protocol), Boomux
//! (`boomux open <shell-id> --workspace <workspace>`), or Claude background
//! attach.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use infomarchy_core::session::{HostKind, SessionHost};
use infomarchy_core::ActionResult;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::process::Command;

/// Default per-request Herdr socket timeout (`herdr-focus.ts`).
pub const HERDR_TIMEOUT_MS: u64 = 1500;
/// Maximum Herdr JSON reply line size (64 KiB).
pub const MAX_HERDR_REPLY_BYTES: usize = 64 * 1024;

/// Strictly whitelisted `/proc/<pid>/environ` keys inspected for multiplexer
/// identity. Never read any other environment variable (may hold secrets).
const MULTIPLEXER_ENV_WHITELIST: &[&str] = &[
    "HERDR_ENV",
    "HERDR_WORKSPACE_ID",
    "HERDR_TAB_ID",
    "HERDR_PANE_ID",
    "HERDR_SOCKET_PATH",
    "BOOMUX_SHELL_ID",
    "BOOMUX_WORKSPACE",
    "BOOMUX_SHELL_NAME",
    "TMUX",
    "TMUX_PANE",
];

/// Validate a Herdr socket path: absolute, ends `.sock`, `<= 256`, no
/// `[\x00-\x1f\x7f\s]` (Nathan's `herdr-focus.ts` fix).
pub fn valid_herdr_socket(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 256
        && path.starts_with('/')
        && path.ends_with(".sock")
        && !path
            .chars()
            .any(|c| (c as u32) < 0x20 || c as u32 == 0x7f || c.is_whitespace())
}

/// Resolve a Herdr socket argument (`herdr-focus.ts` `validHerdrSocket`):
/// empty defaults to `<home>/.config/herdr/herdr.sock` (when `home` is non-empty);
/// non-empty must satisfy [`valid_herdr_socket`].
pub fn resolve_herdr_socket(value: &str, home: &str) -> Option<String> {
    let raw = value.trim();
    if raw.is_empty() {
        if home.is_empty() {
            return None;
        }
        let default = Path::new(home).join(".config/herdr/herdr.sock");
        let s = default.to_string_lossy().into_owned();
        return valid_herdr_socket(&s).then_some(s);
    }
    valid_herdr_socket(raw).then(|| raw.to_owned())
}

fn valid_id_segment(seg: &str, prefix: char) -> bool {
    let Some(rest) = seg.strip_prefix(prefix) else {
        return false;
    };
    (1..=32).contains(&rest.len())
        && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `^w[A-Za-z0-9_-]{1,32}$`
pub fn valid_herdr_workspace_id(id: &str) -> bool {
    valid_id_segment(id, 'w')
}

/// `^w[A-Za-z0-9_-]{1,32}:t[A-Za-z0-9_-]{1,32}$`
pub fn valid_herdr_tab_id(id: &str) -> bool {
    let Some((w, t)) = id.split_once(':') else {
        return false;
    };
    valid_id_segment(w, 'w') && valid_id_segment(t, 't')
}

/// `^w[A-Za-z0-9_-]{1,32}:p[A-Za-z0-9_-]{1,32}$`
pub fn valid_herdr_pane_id(id: &str) -> bool {
    let Some((w, p)) = id.split_once(':') else {
        return false;
    };
    valid_id_segment(w, 'w') && valid_id_segment(p, 'p')
}

/// One JSON-RPC-like request sent over Herdr's Unix socket.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HerdrRequest {
    pub id: String,
    pub method: String,
    pub params: BTreeMap<String, String>,
}

/// Build `workspace.focus` → `tab.focus` → `pane.focus` requests for each
/// well-formed ID (`herdr-focus.ts` `herdrFocusRequests`).
pub fn herdr_focus_requests(
    workspace_id: &str,
    tab_id: &str,
    pane_id: &str,
) -> Vec<HerdrRequest> {
    let mut requests = Vec::new();
    if valid_herdr_workspace_id(workspace_id) {
        requests.push(HerdrRequest {
            id: "infomarchy:workspace".into(),
            method: "workspace.focus".into(),
            params: BTreeMap::from([("workspace_id".into(), workspace_id.to_owned())]),
        });
    }
    if valid_herdr_tab_id(tab_id) {
        requests.push(HerdrRequest {
            id: "infomarchy:tab".into(),
            method: "tab.focus".into(),
            params: BTreeMap::from([("tab_id".into(), tab_id.to_owned())]),
        });
    }
    if valid_herdr_pane_id(pane_id) {
        requests.push(HerdrRequest {
            id: "infomarchy:pane".into(),
            method: "pane.focus".into(),
            params: BTreeMap::from([("pane_id".into(), pane_id.to_owned())]),
        });
    }
    requests
}

/// Send one newline-delimited JSON request over a fresh Unix socket connection
/// to Herdr (bounded to [`MAX_HERDR_REPLY_BYTES`] and `timeout`).
pub async fn send_herdr_request(
    socket_path: &str,
    request: &HerdrRequest,
    timeout: Duration,
) -> bool {
    if !valid_herdr_socket(socket_path) {
        return false;
    }
    let fut = async {
        let mut stream = UnixStream::connect(socket_path).await.ok()?;
        let mut line = serde_json::to_string(request).ok()?;
        line.push('\n');
        stream.write_all(line.as_bytes()).await.ok()?;
        stream.flush().await.ok()?;

        let mut buf = Vec::with_capacity(256);
        let mut chunk = [0u8; 1024];
        loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return Some(false); // closed before newline
            }
            if let Some(nl) = chunk[..n].iter().position(|&b| b == b'\n') {
                if buf.len() + nl > MAX_HERDR_REPLY_BYTES {
                    return Some(false);
                }
                buf.extend_from_slice(&chunk[..nl]);
                break;
            }
            if buf.len() + n > MAX_HERDR_REPLY_BYTES {
                return Some(false);
            }
            buf.extend_from_slice(&chunk[..n]);
        }

        let reply: serde_json::Value = serde_json::from_slice(&buf).ok()?;
        let obj = reply.as_object()?;
        let ok = obj.get("id").and_then(|v| v.as_str()) == Some(request.id.as_str())
            && obj.contains_key("result")
            && !obj.contains_key("error");
        Some(ok)
    };

    tokio::time::timeout(timeout, fut).await.ok().flatten().unwrap_or(false)
}

/// Send Herdr focus requests sequentially, opening **one connection per
/// request** (`herdr-focus.ts` `sendHerdrRequests`). Continues after failures
/// and returns the number of successful replies.
pub async fn send_herdr_requests(
    socket_path: &str,
    requests: &[HerdrRequest],
    timeout: Duration,
) -> usize {
    let mut ok = 0;
    for req in requests {
        if send_herdr_request(socket_path, req, timeout).await {
            ok += 1;
        }
    }
    ok
}

/// Validate a tmux pane ID (`^%\d{1,9}$`).
pub fn valid_tmux_pane_id(pane_id: &str) -> bool {
    let Some(digits) = pane_id.strip_prefix('%') else {
        return false;
    };
    (1..=9).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Validate a tmux server socket path (`^/[A-Za-z0-9_./-]{1,255}$`).
pub fn valid_tmux_socket(sock: &str) -> bool {
    let Some(rest) = sock.strip_prefix('/') else {
        return false;
    };
    (1..=255).contains(&rest.len())
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-'))
}

/// Build the three tmux argv commands (`select-window`, `select-pane`,
/// `switch-client`) for `pane_id` on optional `server` socket.
pub fn tmux_focus_commands(server: Option<&str>, pane_id: &str) -> Option<Vec<Vec<String>>> {
    if !valid_tmux_pane_id(pane_id) {
        return None;
    }
    let mut prefix = vec!["tmux".to_owned()];
    if let Some(s) = server.filter(|s| !s.is_empty()) {
        if !valid_tmux_socket(s) {
            return None;
        }
        prefix.push("-S".to_owned());
        prefix.push(s.to_owned());
    }
    let build = |sub: &str| {
        let mut cmd = prefix.clone();
        cmd.push(sub.to_owned());
        cmd.push("-t".to_owned());
        cmd.push(pane_id.to_owned());
        cmd
    };
    Some(vec![build("select-window"), build("select-pane"), build("switch-client")])
}

/// Execute tmux pane focus commands sequentially via argv (no shell).
pub async fn focus_tmux_pane(server: Option<&str>, pane_id: &str) -> bool {
    let Some(cmds) = tmux_focus_commands(server, pane_id) else {
        return false;
    };
    let mut any_ok = false;
    for argv in cmds {
        let Some((prog, args)) = argv.split_first() else {
            continue;
        };
        let mut cmd = Command::new(prog);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Ok(Ok(status)) =
            tokio::time::timeout(Duration::from_millis(1500), cmd.status()).await
            && status.success()
        {
            any_ok = true;
        }
    }
    any_ok
}

/// Validate a Boomux shell ID (`^[A-Za-z0-9][A-Za-z0-9_.:-]{7,63}$`).
pub fn valid_boomux_shell_id(shell_id: &str) -> bool {
    let bytes = shell_id.as_bytes();
    (8..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

/// Validate a Boomux workspace name (`^[A-Za-z0-9][A-Za-z0-9 _.:-]{0,63}$`).
pub fn valid_boomux_workspace(workspace: &str) -> bool {
    let bytes = workspace.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'_' | b'.' | b':' | b'-'))
}

/// Build `["boomux", "open", <shell-id>, "--workspace", <workspace-name>]`
/// (workspace flag omitted if `workspace` is empty or invalid).
pub fn boomux_focus_command(shell_id: &str, workspace: Option<&str>) -> Option<Vec<String>> {
    if !valid_boomux_shell_id(shell_id) {
        return None;
    }
    let mut argv = vec!["boomux".to_owned(), "open".to_owned(), shell_id.to_owned()];
    if let Some(ws) = workspace.filter(|w| valid_boomux_workspace(w)) {
        argv.push("--workspace".to_owned());
        argv.push(ws.to_owned());
    }
    Some(argv)
}

/// Spawn `boomux open <shell-id> [--workspace <workspace>]` via argv only.
pub async fn focus_boomux_shell(shell_id: &str, workspace: Option<&str>) -> bool {
    let Some(argv) = boomux_focus_command(shell_id, workspace) else {
        return false;
    };
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    matches!(
        tokio::time::timeout(Duration::from_millis(2000), cmd.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

/// Parse whitelisted multiplexer env vars of a live process into [`SessionHost`] entries.
pub fn hosts_from_whitelisted_env(env: &std::collections::HashMap<String, String>) -> Vec<SessionHost> {
    let mut hosts = Vec::new();
    if env.get("HERDR_ENV").map(String::as_str) == Some("1") {
        let ws = env.get("HERDR_WORKSPACE_ID").filter(|s| valid_herdr_workspace_id(s)).cloned();
        let tab = env.get("HERDR_TAB_ID").filter(|s| valid_herdr_tab_id(s)).cloned();
        let pane = env.get("HERDR_PANE_ID").filter(|s| valid_herdr_pane_id(s)).cloned();
        if ws.is_some() || tab.is_some() || pane.is_some() {
            let socket = env
                .get("HERDR_SOCKET_PATH")
                .filter(|s| valid_herdr_socket(s))
                .cloned();
            hosts.push(SessionHost {
                kind: HostKind::Herdr,
                label: "Herdr".into(),
                workspace_id: ws,
                tab_id: tab,
                pane_id: pane,
                socket,
                ..Default::default()
            });
        }
    }
    if let Some(shell_id) = env.get("BOOMUX_SHELL_ID").filter(|s| valid_boomux_shell_id(s)) {
        let workspace = env.get("BOOMUX_WORKSPACE").filter(|s| valid_boomux_workspace(s)).cloned();
        let shell = env.get("BOOMUX_SHELL_NAME").cloned();
        hosts.push(SessionHost {
            kind: HostKind::Boomux,
            label: "Boomux".into(),
            shell_id: Some(shell_id.clone()),
            workspace,
            shell,
            ..Default::default()
        });
    }
    let tmux_pane = env.get("TMUX_PANE").filter(|s| valid_tmux_pane_id(s)).cloned();
    let tmux_server = env
        .get("TMUX")
        .and_then(|v| v.split(',').next())
        .filter(|s| valid_tmux_socket(s))
        .map(str::to_owned);
    if tmux_pane.is_some() || tmux_server.is_some() {
        hosts.push(SessionHost {
            kind: HostKind::Tmux,
            label: "tmux".into(),
            pane_id: tmux_pane,
            server: tmux_server,
            ..Default::default()
        });
    }
    hosts
}

fn is_claude_bg_daemon(argv: &[String]) -> bool {
    let head = argv.first().map(String::as_str).unwrap_or("");
    head == "claude bg-pty-host"
        || head.ends_with("/claude bg-pty-host")
        || ((head == "claude" || head.ends_with("/claude"))
            && argv.get(1).map(String::as_str) == Some("bg-pty-host"))
}

fn find_window_for_pid(
    ancestors: &[i32],
    hosts: &[SessionHost],
    clients: &[crate::hyprland::HyprClient],
) -> Option<String> {
    // 1. Direct ancestor PID match in Hyprland clients
    for &anc in ancestors {
        if let Some(c) = clients.iter().find(|c| c.pid == anc)
            && let Some(addr) = crate::hyprland::valid_window_address(&c.address)
        {
            return Some(addr);
        }
    }
    // 2. Boomux window title match (`boomux:shell:<node>:<shell-id> ...`)
    for host in hosts.iter().filter(|h| h.kind == HostKind::Boomux) {
        if let Some(shell_id) = host.shell_id.as_deref() {
            let marker = format!(":{shell_id}");
            let exact: Vec<_> = clients
                .iter()
                .filter(|c| {
                    c.title.starts_with("boomux:shell:")
                        && c.title
                            .split_whitespace()
                            .next()
                            .is_some_and(|tok| tok.ends_with(&marker))
                })
                .collect();
            if exact.len() == 1
                && let Some(addr) = crate::hyprland::valid_window_address(&exact[0].address)
            {
                return Some(addr);
            }
        }
    }
    None
}

async fn find_tmux_client_window(
    server: Option<&str>,
    pane_id: &str,
    clients: &[crate::hyprland::HyprClient],
) -> Option<String> {
    if !valid_tmux_pane_id(pane_id) {
        return None;
    }
    let mut cmd = Command::new("tmux");
    if let Some(s) = server.filter(|s| !s.is_empty()) {
        if !valid_tmux_socket(s) {
            return None;
        }
        cmd.args(["-S", s]);
    }
    cmd.args(["list-clients", "-F", "#{client_pid}\t#{session_name}"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_millis(1200), cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let proc_root = Path::new("/proc");
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some(raw_pid) = line.split('\t').next() else {
            continue;
        };
        let Ok(client_pid) = raw_pid.trim().parse::<i32>() else {
            continue;
        };
        let ancestors = crate::pidcheck::process_ancestors_in(client_pid, proc_root);
        for anc in ancestors {
            if let Some(c) = clients.iter().find(|c| c.pid == anc)
                && let Some(addr) = crate::hyprland::valid_window_address(&c.address)
            {
                return Some(addr);
            }
        }
    }
    None
}

/// Focus a known window address + multiplexer host list (`InfoModel.qml`
/// `focusSession` parity).
pub async fn focus_session_hosts(
    window_address: Option<&str>,
    hosts: &[SessionHost],
    home: &str,
) -> ActionResult {
    let mut focused_any = false;
    if let Some(addr) = window_address {
        let res = crate::hyprland::focus_window(addr).await;
        if res.ok {
            focused_any = true;
        }
    }

    for host in hosts {
        match host.kind {
            HostKind::Herdr => {
                // Not gated on `attached`: Herdr renders all workspaces in one window.
                let reqs = herdr_focus_requests(
                    host.workspace_id.as_deref().unwrap_or(""),
                    host.tab_id.as_deref().unwrap_or(""),
                    host.pane_id.as_deref().unwrap_or(""),
                );
                if !reqs.is_empty()
                    && let Some(sock) =
                        resolve_herdr_socket(host.socket.as_deref().unwrap_or(""), home)
                    && send_herdr_requests(&sock, &reqs, Duration::from_millis(HERDR_TIMEOUT_MS))
                        .await
                        > 0
                {
                    focused_any = true;
                }
            }
            HostKind::Tmux => {
                if let Some(pane) = host.pane_id.as_deref()
                    && host.active_pane != Some(true)
                    && focus_tmux_pane(host.server.as_deref(), pane).await
                {
                    focused_any = true;
                }
            }
            HostKind::Boomux => {
                if let Some(shell_id) = host.shell_id.as_deref()
                    && focus_boomux_shell(shell_id, host.workspace.as_deref()).await
                {
                    focused_any = true;
                }
            }
            HostKind::Background => {
                if window_address.is_none()
                    && let Some(attach_id) = host.attach_id.as_deref()
                {
                    let r = crate::session_control::attach(attach_id).await;
                    if r.ok {
                        return r;
                    }
                }
            }
            HostKind::Unknown => {}
        }
    }

    if focused_any {
        ActionResult::ok("focused session").navigated()
    } else {
        ActionResult::err("no focusable window or multiplexer host found")
    }
}

/// Focus a live session identified by `(provider, pid, started_at)`.
/// Re-verifies process identity via [`crate::pidcheck::same_process`] before
/// reading whitelisted multiplexer variables or focusing any window/pane.
pub async fn focus_session(provider: &str, pid: i32, started_at: i64) -> ActionResult {
    if pid <= 1 {
        return ActionResult::err("invalid session pid");
    }
    if started_at > 0 && !crate::pidcheck::same_process(pid, started_at, provider) {
        return ActionResult::err("session process no longer matches pid/start time");
    }

    let proc_root = Path::new("/proc");
    let env = crate::pidcheck::read_whitelisted_env_in(pid, proc_root, MULTIPLEXER_ENV_WHITELIST);
    let mut hosts = hosts_from_whitelisted_env(&env);
    let ancestors = crate::pidcheck::process_ancestors_in(pid, proc_root);

    for &anc in ancestors.iter().skip(1) {
        let argv = crate::pidcheck::process_argv_in(anc, proc_root);
        if is_claude_bg_daemon(&argv) {
            hosts.push(SessionHost {
                kind: HostKind::Background,
                label: "background · claude daemon".into(),
                ..Default::default()
            });
            break;
        }
    }

    let clients = crate::hyprland::clients().await.unwrap_or_default();
    let mut window_addr = find_window_for_pid(&ancestors, &hosts, &clients);
    if window_addr.is_none()
        && let Some(tmux) = hosts.iter().find(|h| h.kind == HostKind::Tmux)
        && let Some(pane) = tmux.pane_id.as_deref()
    {
        window_addr = find_tmux_client_window(tmux.server.as_deref(), pane, &clients).await;
    }

    let home = infomarchy_core::paths::home_dir().to_string_lossy().into_owned();
    focus_session_hosts(window_addr.as_deref(), &hosts, &home).await
}

/// Validate a swarm ID (`^[\w-]{8,64}$`, matching `swarm-board.ts`).
pub fn valid_swarm_id(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Scan `proc_root` for an `agy` or `antigravity` process holding a file
/// descriptor pointing to `<presence_dir>/<swarm_id>.lock`.
pub fn presence_lock_pid_in(
    swarm_id: &str,
    presence_dir: &Path,
    proc_root: &Path,
) -> Option<i32> {
    if !valid_swarm_id(swarm_id) {
        return None;
    }
    let expected = presence_dir.join(format!("{swarm_id}.lock"));
    let rd = std::fs::read_dir(proc_root).ok()?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else {
            continue;
        };
        let Ok(pid) = s.parse::<i32>() else {
            continue;
        };
        if pid <= 1 {
            continue;
        }
        let Some(comm) = crate::pidcheck::process_comm_in(pid, proc_root) else {
            continue;
        };
        if comm != "agy" && comm != "antigravity" {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(proc_root.join(s).join("fd")) else {
            continue;
        };
        for fd in fds.flatten().take(4096) {
            if let Ok(target) = std::fs::read_link(fd.path())
                && target == expected
            {
                return Some(pid);
            }
        }
    }
    None
}

/// Focus the `agy` coordinator terminal of a swarm.
pub async fn focus_swarm(swarm_id: &str, pid: Option<i32>) -> ActionResult {
    let proc_root = Path::new("/proc");
    let resolved_pid = match pid.filter(|&p| p > 1) {
        Some(p) => p,
        None => {
            if !valid_swarm_id(swarm_id) {
                return ActionResult::err("invalid swarm id");
            }
            let presence_dir: PathBuf = infomarchy_core::paths::agy_dir().join("presence");
            match presence_lock_pid_in(swarm_id, &presence_dir, proc_root) {
                Some(p) => p,
                None => return ActionResult::err("swarm coordinator process not found"),
            }
        }
    };

    // Re-verify target PID actually belongs to agy/antigravity.
    let comm_ok = crate::pidcheck::process_comm_in(resolved_pid, proc_root)
        .is_some_and(|c| c == "agy" || c == "antigravity");
    let argv = crate::pidcheck::process_argv_in(resolved_pid, proc_root);
    let argv_ok = crate::pidcheck::argv_matches_provider(&argv, "agy");
    if !comm_ok && !argv_ok {
        return ActionResult::err("swarm pid does not belong to agy");
    }

    let env =
        crate::pidcheck::read_whitelisted_env_in(resolved_pid, proc_root, MULTIPLEXER_ENV_WHITELIST);
    let hosts = hosts_from_whitelisted_env(&env);
    let ancestors = crate::pidcheck::process_ancestors_in(resolved_pid, proc_root);
    let clients = crate::hyprland::clients().await.unwrap_or_default();
    let mut window_addr = find_window_for_pid(&ancestors, &hosts, &clients);
    if window_addr.is_none()
        && let Some(tmux) = hosts.iter().find(|h| h.kind == HostKind::Tmux)
        && let Some(pane) = tmux.pane_id.as_deref()
    {
        window_addr = find_tmux_client_window(tmux.server.as_deref(), pane, &clients).await;
    }

    let home = infomarchy_core::paths::home_dir().to_string_lossy().into_owned();
    focus_session_hosts(window_addr.as_deref(), &hosts, &home).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::net::UnixListener;

    #[test]
    fn herdr_socket_validation() {
        // Test invariant #52 (including Nathan's DEL 0x7f fix)
        assert!(valid_herdr_socket("/run/user/1000/herdr/s.sock"));
        assert!(!valid_herdr_socket("/tmp/a b.sock"));
        assert!(!valid_herdr_socket("/tmp/a\u{7f}.sock"));
        assert!(!valid_herdr_socket("/tmp/a\x01.sock"));
        assert!(!valid_herdr_socket("rel.sock"));
        assert!(!valid_herdr_socket("/tmp/notasocket"));
        assert!(!valid_herdr_socket("/tmp/x.sock; rm -rf"));

        assert_eq!(
            resolve_herdr_socket("/home/u/.config/herdr/herdr.sock", "/home/u").as_deref(),
            Some("/home/u/.config/herdr/herdr.sock")
        );
        assert_eq!(
            resolve_herdr_socket("", "/home/u").as_deref(),
            Some("/home/u/.config/herdr/herdr.sock")
        );
        assert_eq!(resolve_herdr_socket("", ""), None);
        assert_eq!(resolve_herdr_socket("relative.sock", "/home/u"), None);
        assert_eq!(resolve_herdr_socket("/tmp/x.sock; rm -rf", "/home/u"), None);
        assert_eq!(resolve_herdr_socket("/tmp/notasocket", "/home/u"), None);
        assert_eq!(resolve_herdr_socket("/tmp/del\x7f.sock", "/home/u"), None);
    }

    #[test]
    fn herdr_focus_request_builder_invariants() {
        // Test invariants #53-#56
        let full = herdr_focus_requests("wM", "wM:t1", "wM:p1");
        let summary: Vec<(&str, &str)> = full
            .iter()
            .map(|r| (r.method.as_str(), r.params.values().next().unwrap().as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![("workspace.focus", "wM"), ("tab.focus", "wM:t1"), ("pane.focus", "wM:p1")]
        );

        let pane_only = herdr_focus_requests("", "", "wM:p1");
        assert_eq!(
            pane_only.iter().map(|r| r.method.as_str()).collect::<Vec<_>>(),
            vec!["pane.focus"]
        );

        assert!(herdr_focus_requests("M", "t1", "p1").is_empty());
        assert!(herdr_focus_requests("wM\n", "wM:t1;x", "wM:p1 --flag").is_empty());
    }

    #[tokio::test]
    async fn herdr_sends_requests_sequentially_one_per_connection() {
        // Test invariant #57
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let connections = Arc::new(Mutex::new(0usize));

        let seen_srv = Arc::clone(&seen);
        let conn_srv = Arc::clone(&connections);
        let srv = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                *conn_srv.lock().unwrap() += 1;
                let (read, mut write) = stream.into_split();
                let mut reader = BufReader::new(read);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) > 0
                    && let Ok(req) = serde_json::from_str::<serde_json::Value>(line.trim())
                {
                    let method = req["method"].as_str().unwrap_or("").to_owned();
                    let id = req["id"].as_str().unwrap_or("").to_owned();
                    seen_srv.lock().unwrap().push(method.clone());
                    let reply = if method == "pane.focus" {
                        serde_json::json!({
                            "id": id,
                            "error": { "code": "not_found", "message": "no such pane" }
                        })
                    } else {
                        serde_json::json!({ "id": id, "result": { "ok": true } })
                    };
                    let mut out = reply.to_string();
                    out.push('\n');
                    let _ = write.write_all(out.as_bytes()).await;
                    let _ = write.shutdown().await;
                }
            }
        });

        let reqs = herdr_focus_requests("wM", "wM:t1", "wM:p9");
        let ok = send_herdr_requests(
            sock_path.to_str().unwrap(),
            &reqs,
            Duration::from_millis(1000),
        )
        .await;
        srv.await.unwrap();

        assert_eq!(seen.lock().unwrap().as_slice(), ["workspace.focus", "tab.focus", "pane.focus"]);
        assert_eq!(*connections.lock().unwrap(), 3, "must use one connection per request");
        assert_eq!(ok, 2);
    }

    #[tokio::test]
    async fn herdr_dead_socket_resolves_promptly_with_zero() {
        // Test invariant #58
        let started = std::time::Instant::now();
        let reqs = herdr_focus_requests("wM", "", "");
        let ok =
            send_herdr_requests("/nonexistent/herdr.sock", &reqs, Duration::from_millis(500)).await;
        assert_eq!(ok, 0);
        assert!(started.elapsed() < Duration::from_millis(1500));
    }

    #[test]
    fn tmux_and_boomux_validators_and_commands() {
        assert_eq!(
            tmux_focus_commands(Some("/tmp/tmux-1000/default"), "%42").unwrap(),
            vec![
                vec!["tmux", "-S", "/tmp/tmux-1000/default", "select-window", "-t", "%42"],
                vec!["tmux", "-S", "/tmp/tmux-1000/default", "select-pane", "-t", "%42"],
                vec!["tmux", "-S", "/tmp/tmux-1000/default", "switch-client", "-t", "%42"],
            ]
        );
        assert_eq!(
            tmux_focus_commands(None, "%1").unwrap()[0],
            vec!["tmux", "select-window", "-t", "%1"]
        );
        assert!(tmux_focus_commands(None, "42").is_none());
        assert!(tmux_focus_commands(None, "%1;rm").is_none());
        assert!(tmux_focus_commands(Some("relative/sock"), "%1").is_none());
        assert!(tmux_focus_commands(Some("/tmp/bad sock"), "%1").is_none());

        assert_eq!(
            boomux_focus_command("shell_12345678", Some("Main Workspace")).unwrap(),
            vec!["boomux", "open", "shell_12345678", "--workspace", "Main Workspace"]
        );
        assert_eq!(
            boomux_focus_command("shell_12345678", Some("; rm -rf /")).unwrap(),
            vec!["boomux", "open", "shell_12345678"]
        );
        assert!(boomux_focus_command("short", Some("ws")).is_none());
        assert!(boomux_focus_command("../bad_shell_id", Some("ws")).is_none());
    }

    #[test]
    fn presence_lock_lookup_finds_agy_pid() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let presence = root.path().join("presence");
        let proc_root = root.path().join("proc");
        std::fs::create_dir_all(&presence).unwrap();
        let lock = presence.join("swarm-12345678.lock");
        std::fs::write(&lock, "").unwrap();

        let pdir = proc_root.join("7777");
        std::fs::create_dir_all(pdir.join("fd")).unwrap();
        std::fs::write(pdir.join("comm"), "agy\n").unwrap();
        symlink(&lock, pdir.join("fd/5")).unwrap();

        assert_eq!(presence_lock_pid_in("swarm-12345678", &presence, &proc_root), Some(7777));
        assert_eq!(presence_lock_pid_in("../escape", &presence, &proc_root), None);
    }

    #[test]
    fn hosts_from_whitelisted_env_validates_all_multiplexers() {
        let mut env = std::collections::HashMap::new();
        env.insert("HERDR_ENV".into(), "1".into());
        env.insert("HERDR_WORKSPACE_ID".into(), "wM".into());
        env.insert("HERDR_TAB_ID".into(), "wM:t1".into());
        env.insert("HERDR_PANE_ID".into(), "wM:p2".into());
        env.insert("HERDR_SOCKET_PATH".into(), "/tmp/bad\x7f.sock".into());
        env.insert("BOOMUX_SHELL_ID".into(), "shell_12345678".into());
        env.insert("BOOMUX_WORKSPACE".into(), "Dev Box".into());
        env.insert("TMUX".into(), "/tmp/tmux-1000/default,1234,0".into());
        env.insert("TMUX_PANE".into(), "%7".into());

        let hosts = hosts_from_whitelisted_env(&env);
        assert_eq!(hosts.len(), 3);
        assert_eq!(hosts[0].kind, HostKind::Herdr);
        assert_eq!(hosts[0].pane_id.as_deref(), Some("wM:p2"));
        assert_eq!(hosts[0].socket, None, "DEL byte in socket must be rejected");
        assert_eq!(hosts[1].kind, HostKind::Boomux);
        assert_eq!(hosts[1].shell_id.as_deref(), Some("shell_12345678"));
        assert_eq!(hosts[1].workspace.as_deref(), Some("Dev Box"));
        assert_eq!(hosts[2].kind, HostKind::Tmux);
        assert_eq!(hosts[2].server.as_deref(), Some("/tmp/tmux-1000/default"));
        assert_eq!(hosts[2].pane_id.as_deref(), Some("%7"));
    }
}
