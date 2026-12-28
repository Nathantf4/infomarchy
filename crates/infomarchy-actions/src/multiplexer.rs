//! Focus a session's host: Hyprland window, tmux (`select-window`/
//! `select-pane` on the right server socket), herdr (session socket, one
//! request per connection, JSON protocol), boomux, claude background attach.

use infomarchy_core::ActionResult;

pub async fn focus_session(provider: &str, pid: i32, started_at: i64) -> ActionResult {
    let _ = (provider, pid, started_at);
    crate::todo_result("focus session")
}

/// Focus the agy coordinator terminal of a swarm.
pub async fn focus_swarm(swarm_id: &str, pid: Option<i32>) -> ActionResult {
    let _ = (swarm_id, pid);
    crate::todo_result("focus swarm")
}

/// Validate a herdr socket path: absolute, ends `.sock`, ≤256, no
/// `[\x00-\x1f\x7f\s]` (Nathan's uncommitted herdr-focus.ts fix).
pub fn valid_herdr_socket(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 256
        && path.starts_with('/')
        && path.ends_with(".sock")
        && !path.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f || c.is_whitespace())
}

#[cfg(test)]
mod tests {
    #[test]
    fn herdr_socket_validation() {
        assert!(super::valid_herdr_socket("/run/user/1000/herdr/s.sock"));
        assert!(!super::valid_herdr_socket("/tmp/a b.sock"));
        assert!(!super::valid_herdr_socket("/tmp/a\u{7f}.sock"));
        assert!(!super::valid_herdr_socket("rel.sock"));
    }
}
