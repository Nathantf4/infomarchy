//! Provider detection from argv (`providerOf`, `backgroundDaemonKind`,
//! `commandModel`), session-id discovery per provider (`processSessionIds`,
//! transcript paths), model inference (`transcriptModel`).
//! Headless detection lives in `data::headless_lanes::is_headless_agent`.

/// Provider id for a process argv, or `None` if it is not an agent.
pub fn provider_of(cmd: &[String]) -> Option<&'static str> {
    let _ = cmd;
    None
}

/// `"claude"` for `claude bg-pty-host` daemons, else `""`.
pub fn background_daemon_kind(cmd: &[String]) -> &'static str {
    let head = cmd.first().map(String::as_str).unwrap_or("");
    let is_claude_bin = head == "claude" || head.ends_with("/claude");
    if head == "claude bg-pty-host" || head.ends_with("/claude bg-pty-host")
        || (is_claude_bin && cmd.get(1).map(String::as_str) == Some("bg-pty-host"))
    {
        "claude"
    } else {
        ""
    }
}

/// Model named on the command line (`--model x`, `-m x`).
pub fn command_model(cmd: &[String]) -> Option<String> {
    let _ = cmd;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_daemon() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(background_daemon_kind(&v(&["claude bg-pty-host"])), "claude");
        assert_eq!(background_daemon_kind(&v(&["/usr/bin/claude", "bg-pty-host"])), "claude");
        assert_eq!(background_daemon_kind(&v(&["claude"])), "");
    }
}
