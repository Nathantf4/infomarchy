//! Hyprland window ↔ session mapping (`hyprctl clients -j`, terminal pid
//! ancestry, kitty/foot/alacritty/ghostty title rules).

use infomarchy_core::session::WindowRef;

/// One Hyprland client (subset of `hyprctl clients -j`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HyprClient {
    pub address: String,
    pub pid: i32,
    pub class: String,
    pub title: String,
    pub workspace: i32,
}

/// Parse `hyprctl clients -j`.
pub fn parse_clients(json: &str) -> Vec<HyprClient> {
    let _ = json;
    Vec::new()
}

/// Window for an agent pid given its ancestry.
pub fn window_for_pid(pid: i32, clients: &[HyprClient], procs: &crate::ProcTable) -> Option<WindowRef> {
    let _ = (pid, clients, procs);
    None
}
