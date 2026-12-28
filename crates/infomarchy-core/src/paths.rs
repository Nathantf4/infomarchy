//! Filesystem locations. Infomarchy state honours `XDG_STATE_HOME`; Omarchy's
//! theme paths are hard-coded to `$HOME/.local/state` by omarchy-theme-set, so
//! they deliberately do NOT (UI_SPEC §2.1).

use std::path::PathBuf;

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// `${XDG_STATE_HOME:-$HOME/.local/state}/infomarchy`, or `$INFOMARCHY_STATE_DIR`
/// when set (dev isolation from the live QML plugin, tests).
pub fn state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("INFOMARCHY_STATE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state"))
        .join("infomarchy")
}

/// `dashboard.json` (settings, shared with the QML plugin).
pub fn dashboard_json() -> PathBuf {
    state_dir().join("dashboard.json")
}

/// `upstairs.json` (external poller, read-only).
pub fn upstairs_json() -> PathBuf {
    state_dir().join("upstairs.json")
}

/// `prev-<id>.json` rate baselines. The Rust daemon uses id `rs` so it never
/// fights the QML plugin's `prev-bg.json` / `prev-overlay.json`.
pub fn prev_json(instance: &str) -> PathBuf {
    state_dir().join(format!("prev-{instance}.json"))
}

/// Cache files shared in format with the TS collector.
pub fn swarm_board_cache() -> PathBuf {
    state_dir().join("swarm-board-cache.json")
}
pub fn github_activity_cache() -> PathBuf {
    state_dir().join("github-activity.json")
}
pub fn repostate_cache() -> PathBuf {
    state_dir().join("repostate-cache.json")
}

/// `$XDG_RUNTIME_DIR` (falls back to `/run/user/<uid>` via `$UID`, then /tmp).
pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// Daemon socket.
pub fn socket_path() -> PathBuf {
    runtime_dir().join(crate::ipc::SOCKET_NAME)
}

/// Demo-mode runtime marker (never persisted; cleared at start).
pub fn demo_marker() -> PathBuf {
    runtime_dir().join("infomarchy-demo")
}

/// `$HOME/.local/state/omarchy/current` (theme dir, `background` symlink,
/// `theme.generation`, `theme.name`).
pub fn omarchy_current() -> PathBuf {
    home().join(".local/state/omarchy/current")
}

/// User shell.toml override (`[font] base-size`, `[spacing] scale`).
pub fn omarchy_user_shell_toml() -> PathBuf {
    home().join(".config/omarchy/shell.toml")
}

/// agy data dir (swarm boards, presence locks).
pub fn agy_dir() -> PathBuf {
    home().join(".gemini/antigravity-cli")
}

/// `$HOME`.
pub fn home_dir() -> PathBuf {
    home()
}
