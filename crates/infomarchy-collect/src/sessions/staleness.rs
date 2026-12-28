//! Busy / idle / stale / zombie / attention rules (`titleLooksBusy`,
//! `cmdIsTurnInhibitor`, `sessionBusyState`, `attentionSignal`,
//! `sessionStaleness`, `attachStaleness`, `is_quiet`). `headlessBusy`
//! lives in `data::headless_lanes`.

use std::sync::LazyLock;

use infomarchy_core::redact::ui_string;
use infomarchy_core::session::HostKind;
use infomarchy_core::{AiSession, SessionHost};
use regex::Regex;

/// Unattended, non-busy sessions become stale after 6 hours idle.
pub const STALE_AFTER_MS: i64 = 6 * 3_600_000;

static TITLE_BUSY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Processing|🧠|⚙|⏳|…").expect("static regex"));
static INHIBITOR_BIN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)systemd-inhibit$").expect("static regex"));
static INHIBITOR_WHY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)agent turn in progress").expect("static regex"));

static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("static regex"));
static ATTN_CRASH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(crashed|crash)\b").expect("static regex"));
static ATTN_DENIED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(denied|permission denied)\b").expect("static regex"));
static ATTN_FAILED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(failed|failure|blocked|conflict)\b|\berror\s*:").expect("static regex")
});
static ATTN_PERM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(permission|approve|approval)\b").expect("static regex"));
static ATTN_CONFIRM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(confirm|confirmation)\b").expect("static regex"));
static ATTN_QUESTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(question|answer|input required|needs input)\b").expect("static regex")
});
static ATTN_WAITING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bwaiting\b").expect("static regex"));
static ATTN_DONE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)✅|\b(done|complete|completed|finished|ready for review)\b")
        .expect("static regex")
});

/// True when a terminal window title indicates active agent processing.
pub fn title_looks_busy(title: &str) -> bool {
    TITLE_BUSY_RE.is_match(title)
}

/// True when a process is Grok's `systemd-inhibit ... agent turn in progress`.
pub fn cmd_is_turn_inhibitor(cmd: &[String]) -> bool {
    let bin = cmd.first().map(String::as_str).unwrap_or("");
    if !INHIBITOR_BIN_RE.is_match(bin) {
        return false;
    }
    cmd.iter().any(|a| INHIBITOR_WHY_RE.is_match(a))
}

/// Resolve busy state with exact precedence:
/// 1. `registry_busy` (Claude registry)
/// 2. `transcript_busy` (Cursor `turn_ended`)
/// 3. Grok uses `turn_busy` only (ignores sticky title)
/// 4. Others use `title_busy || turn_busy`
pub fn session_busy_state(
    provider: &str,
    registry_busy: Option<bool>,
    transcript_busy: Option<bool>,
    title_busy: bool,
    turn_busy: bool,
) -> bool {
    if let Some(b) = registry_busy {
        return b;
    }
    if let Some(b) = transcript_busy {
        return b;
    }
    if provider == "grok" {
        return turn_busy;
    }
    title_busy || turn_busy
}

/// Attention signal derived from an idle session's window title and git conflict count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionSignal {
    pub state: &'static str,
    pub reason: String,
    pub action: &'static str,
    pub detail: String,
}

/// Port of `ai-ops.ts` `attentionSignal(title, conflicts)`.
pub fn attention_signal(title: &str, conflicts: u32) -> Option<AttentionSignal> {
    let cleaned = ui_string(title, 180);
    let detail = WHITESPACE_RE.replace_all(&cleaned, " ").trim().to_owned();
    if conflicts > 0 {
        return Some(AttentionSignal {
            state: "blocked",
            reason: format!(
                "{conflicts} merge conflict{} need resolution",
                if conflicts == 1 { "" } else { "s" }
            ),
            action: "resolve",
            detail,
        });
    }
    if ATTN_CRASH_RE.is_match(&detail) {
        return Some(AttentionSignal {
            state: "blocked",
            reason: "session appears to have crashed".to_owned(),
            action: "resolve",
            detail,
        });
    }
    if ATTN_DENIED_RE.is_match(&detail) {
        return Some(AttentionSignal {
            state: "blocked",
            reason: "an operation was denied".to_owned(),
            action: "resolve",
            detail,
        });
    }
    if ATTN_FAILED_RE.is_match(&detail) {
        return Some(AttentionSignal {
            state: "blocked",
            reason: "session reports a failure".to_owned(),
            action: "resolve",
            detail,
        });
    }
    if ATTN_PERM_RE.is_match(&detail) {
        return Some(AttentionSignal {
            state: "waiting",
            reason: "waiting for your permission".to_owned(),
            action: "answer",
            detail,
        });
    }
    if ATTN_CONFIRM_RE.is_match(&detail) {
        return Some(AttentionSignal {
            state: "waiting",
            reason: "waiting for your confirmation".to_owned(),
            action: "answer",
            detail,
        });
    }
    if ATTN_QUESTION_RE.is_match(&detail) {
        return Some(AttentionSignal {
            state: "waiting",
            reason: "waiting for your answer".to_owned(),
            action: "answer",
            detail,
        });
    }
    if ATTN_WAITING_RE.is_match(&detail) {
        return Some(AttentionSignal {
            state: "waiting",
            reason: "session is waiting for input".to_owned(),
            action: "answer",
            detail,
        });
    }
    if ATTN_DONE_RE.is_match(&detail) {
        return Some(AttentionSignal {
            state: "done",
            reason: "work appears ready for review".to_owned(),
            action: "review",
            detail,
        });
    }
    None
}

/// Computed staleness details for one session (`sessionStaleness`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StalenessInfo {
    pub idle_since: i64,
    pub idle_ms: i64,
    pub unattended: bool,
    pub stale: bool,
}

fn opt_non_empty(v: &Option<String>) -> bool {
    v.as_deref().is_some_and(|s| !s.is_empty())
}

fn herdr_reachable(host: &SessionHost) -> bool {
    host.kind == HostKind::Herdr
        && (opt_non_empty(&host.workspace_id)
            || opt_non_empty(&host.tab_id)
            || opt_non_empty(&host.pane_id))
}

/// Compute `idle_since`, `idle_ms`, `unattended`, and `stale` (`>= 6h` unattended & not busy).
pub fn session_staleness(session: &AiSession, now: i64) -> StalenessInfo {
    let newest = session
        .activity_at
        .max(session.topic_at)
        .max(session.started_at);
    let idle_since = if newest > 0 { newest } else { now };
    let idle_ms = (now - idle_since).max(0);
    let background = session.hosts.iter().any(|h| h.kind == HostKind::Background);
    let attachable = session.hosts.iter().any(|h| {
        herdr_reachable(h)
            || (h.kind == HostKind::Boomux && opt_non_empty(&h.shell_id))
            || (h.kind == HostKind::Background && opt_non_empty(&h.attach_id))
    });
    let unattended = background || (session.window.is_none() && !attachable);
    let stale = unattended && !session.busy && idle_ms >= STALE_AFTER_MS;
    StalenessInfo {
        idle_since,
        idle_ms,
        unattended,
        stale,
    }
}

/// `attachStaleness`: populate `idle_since` and `stale` on every session.
pub fn attach_staleness(sessions: &mut [AiSession], now: i64) {
    for session in sessions.iter_mut() {
        let info = session_staleness(session, now);
        session.idle_since = info.idle_since;
        session.stale = info.stale;
    }
}

/// A session is "quiet" when idle longer than `quiet_minutes` (UI hides it
/// when `hideQuietSessions`). Respects `activity_at` so headless lanes remain
/// visible during their first idle hour after transcript activity.
pub fn is_quiet(s: &AiSession, now: i64, quiet_minutes: u32) -> bool {
    let last_active = s.idle_since.max(s.activity_at);
    !s.busy
        && s.attention.is_empty()
        && quiet_minutes > 0
        && last_active > 0
        && now - last_active > i64::from(quiet_minutes) * 60_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::session::WindowRef;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn title_looks_busy_and_inhibitor_g1_g2() {
        assert!(title_looks_busy("🧠 Processing request."));
        assert!(title_looks_busy("⚙️ Processing request."));
        assert!(!title_looks_busy("✅ All five PRs checked"));
        assert!(!title_looks_busy("wallpaper.Larry"));

        assert!(cmd_is_turn_inhibitor(&v(&[
            "systemd-inhibit", "--what=idle", "--who=grok", "--why=agent turn in progress", "sleep", "infinity"
        ])));
        assert!(cmd_is_turn_inhibitor(&v(&[
            "/usr/bin/systemd-inhibit", "--what=idle", "--who=grok", "--why=agent turn in progress", "sleep", "infinity"
        ])));
        assert!(!cmd_is_turn_inhibitor(&v(&[
            "systemd-inhibit", "--what=sleep", "--who=Omarchy", "--why=Lock screen before suspend"
        ])));
        assert!(!cmd_is_turn_inhibitor(&v(&["grok", "--yolo"])));
    }

    #[test]
    fn session_busy_precedence_g3() {
        assert!(session_busy_state("cursor", None, Some(true), false, false));
        assert!(!session_busy_state("cursor", None, Some(false), true, true));
        assert!(!session_busy_state("cursor", Some(false), Some(true), false, false));
        assert!(session_busy_state("claude", Some(true), None, false, false));
        assert!(!session_busy_state("grok", None, None, true, false));
        assert!(session_busy_state("grok", None, None, false, true));
        assert!(session_busy_state("codex", None, None, true, false));
        assert!(session_busy_state("codex", None, None, false, true));
        assert!(!session_busy_state("codex", None, None, false, false));
        assert!(session_busy_state("cursor", None, None, true, false));
    }

    #[test]
    fn staleness_and_zombies_g6_g7() {
        let now = 1_788_609_600_000i64; // 2026-09-05 12:00 UTC
        let hours_ago = |h: i64| now - h * 3_600_000;

        // Herdr with any id is reachable -> never stale
        for host in [
            SessionHost { kind: HostKind::Herdr, workspace_id: Some("w1".into()), ..Default::default() },
            SessionHost { kind: HostKind::Herdr, tab_id: Some("w1:t1".into()), ..Default::default() },
            SessionHost { kind: HostKind::Herdr, pane_id: Some("w1:p1".into()), ..Default::default() },
        ] {
            let s = AiSession { hosts: vec![host], topic_at: hours_ago(45), ..Default::default() };
            let st = session_staleness(&s, now);
            assert!(!st.unattended && !st.stale);
        }

        // Herdr with no ids -> unreachable -> stale
        let bare_herdr = AiSession {
            hosts: vec![SessionHost { kind: HostKind::Herdr, ..Default::default() }],
            topic_at: hours_ago(45),
            ..Default::default()
        };
        assert!(session_staleness(&bare_herdr, now).stale);

        // Background (with or without attachId) -> stale at 7h
        for attach in [None, Some("2f866b35".to_owned())] {
            let bg = AiSession {
                hosts: vec![SessionHost { kind: HostKind::Background, attach_id: attach, ..Default::default() }],
                topic_at: hours_ago(7),
                ..Default::default()
            };
            assert!(session_staleness(&bg, now).stale);
        }

        // G7 zombie checks at 6h + 1m
        let old = now - STALE_AFTER_MS - 60_000;
        assert!(session_staleness(&AiSession { started_at: old, ..Default::default() }, now).stale);
        // Window present -> not stale
        let with_win = AiSession {
            started_at: old,
            hosts: vec![SessionHost { kind: HostKind::Herdr, ..Default::default() }],
            window: Some(WindowRef { address: "0x1".into(), ..Default::default() }),
            ..Default::default()
        };
        assert!(!session_staleness(&with_win, now).stale);
        // Busy -> not stale
        let busy_bg = AiSession {
            started_at: old,
            busy: true,
            hosts: vec![SessionHost { kind: HostKind::Background, attach_id: Some("x".into()), ..Default::default() }],
            ..Default::default()
        };
        assert!(!session_staleness(&busy_bg, now).stale);
        // Recent prompt -> not stale
        let recent_bg = AiSession {
            started_at: old,
            topic_at: hours_ago(1),
            hosts: vec![SessionHost { kind: HostKind::Background, attach_id: Some("x".into()), ..Default::default() }],
            ..Default::default()
        };
        assert!(!session_staleness(&recent_bg, now).stale);

        // idleSince picks max(activityAt, topicAt, startedAt)
        assert_eq!(session_staleness(&AiSession { started_at: 1000, topic_at: 5000, ..Default::default() }, now).idle_since, 5000);
        assert_eq!(session_staleness(&AiSession { started_at: 7000, topic_at: 0, ..Default::default() }, now).idle_since, 7000);
        assert_eq!(
            session_staleness(&AiSession { started_at: 1000, topic_at: 5000, activity_at: 9000, ..Default::default() }, now).idle_since,
            9000
        );

        // Quiet hiding respects activityAt (stays visible within first idle hour)
        let mut hl = AiSession {
            started_at: hours_ago(4),
            topic_at: hours_ago(2),
            activity_at: now - 180_000, // 3 min ago
            ..Default::default()
        };
        attach_staleness(std::slice::from_mut(&mut hl), now);
        assert!(!is_quiet(&hl, now, 60));
    }
}
