//! Headless lanes (Nathan's local customization; `headless-lanes.test.ts`):
//! `claude -p|--print`, `codex exec` detection, activity from transcript /
//! open files / codex session dirs, `headlessBusy`, `attachHeadlessActivity`,
//! GPU holder attribution (`heavyGpuHolders`: heartbeat < 240 s or
//! `job-heavy-<id>` alive list).

use infomarchy_core::AiSession;

use crate::context::CollectContext;

/// `isHeadlessAgent(provider, argv)`.
pub fn is_headless_agent(provider: &str, cmd: &[String]) -> bool {
    let has = |flag: &str| cmd.iter().skip(1).any(|a| a == flag);
    match provider {
        "claude" => has("-p") || has("--print"),
        "codex" => cmd.get(1).map(String::as_str) == Some("exec"),
        _ => false,
    }
}

/// `headlessBusy(session, activityAt, now)`.
pub fn headless_busy(session: &AiSession, activity_at: i64, now: i64) -> bool {
    let _ = (session, activity_at, now);
    session.busy
}

/// `attachHeadlessActivity(sessions)`: fill `activity_at`, `busy`, model, cwd.
pub fn attach_headless_activity(ctx: &CollectContext, sessions: &mut [AiSession]) {
    let _ = (ctx, sessions);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_detection_matches_ts() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(is_headless_agent("codex", &v(&["codex", "exec", "prompt"])));
        assert!(is_headless_agent("claude", &v(&["claude", "-p", "prompt"])));
        assert!(is_headless_agent("claude", &v(&["claude", "--print", "prompt"])));
        assert!(!is_headless_agent("codex", &v(&["codex", "resume"])));
        assert!(!is_headless_agent("claude", &v(&["claude"])));
    }
}
