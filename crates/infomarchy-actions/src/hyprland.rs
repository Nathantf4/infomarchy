//! `hyprctl` wrapper. Hyprland >= 0.56 takes Lua in `hyprctl dispatch`
//! (`hl.dispatch(...)`), older takes `dispatcher arg` — detect via
//! `hyprctl version -j` once and cache.

use infomarchy_core::ActionResult;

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

/// `hyprctl -j monitors`.
pub async fn monitors() -> Vec<Monitor> {
    Vec::new()
}

/// `hyprctl -j getoption decoration:rounding` → `.int` (card radius).
pub async fn rounding() -> Option<i64> {
    None
}

/// Hyprland >= 0.56?
pub async fn uses_lua_dispatch() -> bool {
    true
}

/// Focus a client by address (validated `0x[0-9a-f]+`).
pub async fn focus_window(address: &str) -> ActionResult {
    let _ = address;
    crate::todo_result("focus window")
}

/// Is a fullscreen window on `monitor`'s active workspace (pause animations)?
pub async fn monitor_has_fullscreen(monitor: &str) -> bool {
    let _ = monitor;
    false
}
