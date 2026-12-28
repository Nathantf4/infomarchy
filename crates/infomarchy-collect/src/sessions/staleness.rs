//! Busy / idle / stale / zombie / attention rules (`attachStaleness`,
//! idle-since tracking, crash detection, quiet sessions). `headlessBusy`
//! lives in `data::headless_lanes`.

use infomarchy_core::AiSession;

/// `attachStaleness`.
pub fn attach_staleness(sessions: &mut [AiSession], now: i64) {
    let _ = (sessions, now);
}

/// A session is "quiet" when idle longer than `quiet_minutes` (UI hides it
/// when `hideQuietSessions`).
pub fn is_quiet(s: &AiSession, now: i64, quiet_minutes: u32) -> bool {
    !s.busy && s.attention.is_empty() && quiet_minutes > 0
        && s.idle_since > 0 && now - s.idle_since > i64::from(quiet_minutes) * 60_000
}
