//! `hyprctl` wrapper. Hyprland >= 0.56 takes Lua in `hyprctl dispatch`
//! (`hl.dsp.*`), older takes `dispatcher arg` — detect via `hyprctl version -j`
//! once and cache.

use std::process::Stdio;
use std::time::Duration;

use infomarchy_core::ActionResult;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::OnceCell;

/// Maximum bytes accepted from a `hyprctl` stdout response (4 MiB).
pub const MAX_HYPRCTL_BYTES: usize = 4 * 1024 * 1024;

/// Default deadline for short `hyprctl` queries/dispatches.
const HYPRCTL_TIMEOUT: Duration = Duration::from_millis(1500);

/// Cached Hyprland >= 0.56 Lua dispatch capability.
static LUA_DISPATCH_CACHE: OnceCell<bool> = OnceCell::const_new();

/// One monitor (`hyprctl -j monitors`).
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct Monitor {
    pub id: i32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub scale: f32,
    pub transform: i32,
    pub focused: bool,
}

/// A Hyprland client entry (`hyprctl clients -j`).
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct HyprClient {
    pub address: String,
    pub pid: i32,
    pub at: [i32; 2],
    pub size: [i32; 2],
    pub title: String,
    pub class: String,
    pub workspace: HyprWorkspaceRef,
}

/// Workspace reference inside `hyprctl clients -j` or `monitors -j`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct HyprWorkspaceRef {
    pub id: i32,
    pub name: String,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawMonitor {
    name: String,
    active_workspace: HyprWorkspaceRef,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct RawWorkspace {
    id: i32,
    hasfullscreen: bool,
}

/// Validate a Hyprland hexadecimal client address (`^0x[0-9a-f]{1,32}$`),
/// normalizing to lowercase. Rejects `title:` selectors and shell metacharacters.
pub fn valid_window_address(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let hex = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X"))?;
    if hex.is_empty() || hex.len() > 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("0x{}", hex.to_ascii_lowercase()))
}

/// Parse `hyprctl version -j` JSON output and determine whether Hyprland >= 0.56
/// Lua dispatch syntax is active.
pub fn parse_lua_dispatch_version(json: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json) else {
        return false;
    };
    let ver = val
        .get("tag")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| val.get("version").and_then(|v| v.as_str()))
        .unwrap_or("");
    let re = regex::Regex::new(r"(\d+)\.(\d+)").expect("static regex");
    let Some(caps) = re.captures(ver) else {
        return false;
    };
    let major: u32 = caps[1].parse().unwrap_or(0);
    let minor: u32 = caps[2].parse().unwrap_or(0);
    major > 0 || minor >= 56
}

/// Parse `hyprctl -j getoption decoration:rounding` → `.int`.
pub fn parse_rounding(json: &str) -> Option<i64> {
    let val: serde_json::Value = serde_json::from_str(json).ok()?;
    val.get("int").and_then(|v| v.as_i64())
}

/// Parse `hyprctl -j monitors` + `hyprctl -j workspaces` to determine whether
/// `monitor_name`'s active workspace currently has a fullscreen client.
pub fn parse_monitor_fullscreen(
    monitors_json: &str,
    workspaces_json: &str,
    monitor_name: &str,
) -> bool {
    let Ok(mons) = serde_json::from_str::<Vec<RawMonitor>>(monitors_json) else {
        return false;
    };
    let Some(mon) = mons.iter().find(|m| m.name == monitor_name) else {
        return false;
    };
    let ws_id = mon.active_workspace.id;
    let Ok(workspaces) = serde_json::from_str::<Vec<RawWorkspace>>(workspaces_json) else {
        return false;
    };
    workspaces.iter().any(|w| w.id == ws_id && w.hasfullscreen)
}

/// Build the exact `hyprctl` argv to focus a client window by address.
pub fn focus_window_argv(address: &str, lua: bool) -> Option<Vec<String>> {
    let addr = valid_window_address(address)?;
    if lua {
        Some(vec![
            "hyprctl".into(),
            "dispatch".into(),
            format!("hl.dsp.focus({{ window = \"address:{addr}\" }})"),
        ])
    } else {
        Some(vec![
            "hyprctl".into(),
            "dispatch".into(),
            "focuswindow".into(),
            format!("address:{addr}"),
        ])
    }
}

/// Build the exact `hyprctl` argv to move a client window silently to workspace
/// `1..=10` (matches `InfoModel.qml` `moveWindowToWorkspace`).
pub fn move_window_argv(address: &str, workspace: u32, lua: bool) -> Option<Vec<String>> {
    if !(1..=10).contains(&workspace) {
        return None;
    }
    let addr = valid_window_address(address)?;
    if lua {
        Some(vec![
            "hyprctl".into(),
            "dispatch".into(),
            format!(
                "hl.dsp.window.move({{ window = \"address:{addr}\", workspace = \"{workspace}\", follow = false }})"
            ),
        ])
    } else {
        Some(vec![
            "hyprctl".into(),
            "dispatch".into(),
            "movetoworkspacesilent".into(),
            format!("{workspace},address:{addr}"),
        ])
    }
}

/// Run `hyprctl` with explicit argv, bounded stdout, and a firm deadline.
pub(crate) async fn run_hyprctl(args: &[&str], timeout: Duration) -> anyhow::Result<String> {
    let mut cmd = Command::new("hyprctl");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let mut stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("missing stdout"))?;

    let fut = async {
        let mut buf = Vec::new();
        let mut limited = (&mut stdout).take((MAX_HYPRCTL_BYTES + 1) as u64);
        limited.read_to_end(&mut buf).await?;
        if buf.len() > MAX_HYPRCTL_BYTES {
            anyhow::bail!("hyprctl output exceeded {MAX_HYPRCTL_BYTES} bytes");
        }
        let status = child.wait().await?;
        if !status.success() {
            anyhow::bail!("hyprctl exited with {status}");
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    };

    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| anyhow::anyhow!("hyprctl timed out"))?
}

/// `hyprctl -j monitors`.
pub async fn monitors() -> Vec<Monitor> {
    let Ok(raw) = run_hyprctl(&["-j", "monitors"], HYPRCTL_TIMEOUT).await else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// Currently focused monitor from `hyprctl -j monitors`.
pub async fn focused_monitor() -> Option<Monitor> {
    monitors().await.into_iter().find(|m| m.focused)
}

/// `hyprctl -j getoption decoration:rounding` → `.int` (card radius).
pub async fn rounding() -> Option<i64> {
    let raw = run_hyprctl(&["-j", "getoption", "decoration:rounding"], HYPRCTL_TIMEOUT)
        .await
        .ok()?;
    parse_rounding(&raw)
}

/// `hyprctl clients -j`.
pub async fn clients() -> anyhow::Result<Vec<HyprClient>> {
    let raw = run_hyprctl(&["clients", "-j"], Duration::from_millis(4000)).await?;
    let parsed: Vec<HyprClient> = serde_json::from_str(&raw)?;
    Ok(parsed)
}

/// Hyprland >= 0.56? Detected once via `hyprctl version -j` and cached.
pub async fn uses_lua_dispatch() -> bool {
    *LUA_DISPATCH_CACHE
        .get_or_init(|| async {
            match run_hyprctl(&["version", "-j"], Duration::from_millis(800)).await {
                Ok(raw) => parse_lua_dispatch_version(&raw),
                Err(_) => false,
            }
        })
        .await
}

/// Focus a client by address (validated `0x[0-9a-f]+`).
pub async fn focus_window(address: &str) -> ActionResult {
    let lua = uses_lua_dispatch().await;
    let Some(argv) = focus_window_argv(address, lua) else {
        return ActionResult::err("invalid window address");
    };
    let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
    match run_hyprctl(&args, HYPRCTL_TIMEOUT).await {
        Ok(_) => ActionResult::ok("focused window").navigated(),
        Err(e) => ActionResult::err(format!("focus window failed: {e}")),
    }
}

/// Move a client window silently to workspace `1..=10`.
pub async fn move_window_to_workspace(address: &str, workspace: u32) -> ActionResult {
    let lua = uses_lua_dispatch().await;
    let Some(argv) = move_window_argv(address, workspace, lua) else {
        return ActionResult::err("invalid window address or workspace (must be 1..=10)");
    };
    let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
    match run_hyprctl(&args, HYPRCTL_TIMEOUT).await {
        Ok(_) => ActionResult::ok(format!("moved window to workspace {workspace}")),
        Err(e) => ActionResult::err(format!("move window failed: {e}")),
    }
}

/// Is a fullscreen window on `monitor`'s active workspace (pause animations)?
pub async fn monitor_has_fullscreen(monitor: &str) -> bool {
    if monitor.is_empty() {
        return false;
    }
    let (mons, ws) = tokio::join!(
        run_hyprctl(&["-j", "monitors"], HYPRCTL_TIMEOUT),
        run_hyprctl(&["-j", "workspaces"], HYPRCTL_TIMEOUT),
    );
    match (mons, ws) {
        (Ok(m), Ok(w)) => parse_monitor_fullscreen(&m, &w, monitor),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_validation_rejects_selectors_and_injection() {
        assert_eq!(valid_window_address("0xAbC123").as_deref(), Some("0xabc123"));
        assert_eq!(valid_window_address("0X00ff").as_deref(), Some("0x00ff"));
        assert_eq!(valid_window_address("title:anything"), None);
        assert_eq!(valid_window_address("0x123; grim /tmp/leak"), None);
        assert_eq!(valid_window_address("abc123"), None);
        assert_eq!(valid_window_address("0x"), None);
        assert_eq!(valid_window_address(""), None);
        // Over 32 hex digits rejected
        assert_eq!(valid_window_address(&format!("0x{}", "a".repeat(33))), None);
    }

    #[test]
    fn lua_dispatch_version_detection() {
        assert!(parse_lua_dispatch_version(r#"{"tag":"v0.56.0"}"#));
        assert!(parse_lua_dispatch_version(r#"{"tag":"v0.57.2-1"}"#));
        assert!(parse_lua_dispatch_version(r#"{"version":"1.0.0"}"#));
        assert!(!parse_lua_dispatch_version(r#"{"tag":"v0.55.9"}"#));
        assert!(!parse_lua_dispatch_version(r#"{"tag":"v0.49.0"}"#));
        assert!(!parse_lua_dispatch_version("not-json"));
    }

    #[test]
    fn focus_and_move_argv_both_modes() {
        assert_eq!(
            focus_window_argv("0xAbC", true).unwrap(),
            vec![
                "hyprctl",
                "dispatch",
                r#"hl.dsp.focus({ window = "address:0xabc" })"#,
            ]
        );
        assert_eq!(
            focus_window_argv("0xAbC", false).unwrap(),
            vec!["hyprctl", "dispatch", "focuswindow", "address:0xabc"]
        );
        assert!(focus_window_argv("title:firefox", true).is_none());

        assert_eq!(
            move_window_argv("0x1a2B", 4, true).unwrap(),
            vec![
                "hyprctl",
                "dispatch",
                r#"hl.dsp.window.move({ window = "address:0x1a2b", workspace = "4", follow = false })"#,
            ]
        );
        assert_eq!(
            move_window_argv("0x1a2B", 10, false).unwrap(),
            vec!["hyprctl", "dispatch", "movetoworkspacesilent", "10,address:0x1a2b"]
        );
        assert!(move_window_argv("0x1a2B", 0, true).is_none());
        assert!(move_window_argv("0x1a2B", 11, true).is_none());
        assert!(move_window_argv("bad", 3, false).is_none());
    }

    #[test]
    fn rounding_and_fullscreen_parsers() {
        assert_eq!(parse_rounding(r#"{"option":"decoration:rounding","int":0,"set":true}"#), Some(0));
        assert_eq!(parse_rounding(r#"{"int":8}"#), Some(8));
        assert_eq!(parse_rounding("bad"), None);

        let mons = r#"[{"name":"DP-3","activeWorkspace":{"id":2,"name":"2"}},{"name":"DP-1","activeWorkspace":{"id":5,"name":"5"}}]"#;
        let ws = r#"[{"id":2,"hasfullscreen":true},{"id":5,"hasfullscreen":false}]"#;
        assert!(parse_monitor_fullscreen(mons, ws, "DP-3"));
        assert!(!parse_monitor_fullscreen(mons, ws, "DP-1"));
        assert!(!parse_monitor_fullscreen(mons, ws, "DP-99"));
    }
}
