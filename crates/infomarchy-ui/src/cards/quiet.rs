//! Quiet-session grouping (`hideQuietSessions`, `sessionQuietMinutes`,
//! `sessionGroups` collapse state; `grok-bot` collapsed by default).

use infomarchy_core::{AiSession, DashboardSettings};

/// Split sessions into (visible, quiet) per settings.
pub fn partition<'a>(sessions: &'a [AiSession], settings: &DashboardSettings, now: i64) -> (Vec<&'a AiSession>, Vec<&'a AiSession>) {
    let quiet_ms = i64::from(settings.session_quiet_minutes) * 60_000;
    sessions.iter().partition(|s| {
        !settings.hide_quiet_sessions || quiet_ms == 0 || s.busy || !s.attention.is_empty()
            || s.idle_since == 0 || now - s.idle_since <= quiet_ms
    })
}
