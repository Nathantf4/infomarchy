//! Desktop notification events (`notification-events.ts`): attention episodes
//! and ended sessions with the 2-poll disappearance rule.

use std::collections::{HashMap, HashSet};

use infomarchy_core::notification::Urgency;
use infomarchy_core::{AiSession, NotificationEvent, TrackedSession};

const MAX_TRACKED: usize = 256;

fn clean(value: &str, limit: usize) -> String {
    value
        .chars()
        .take(limit)
        .map(|c| if (c as u32) < 0x20 || c as u32 == 0x7f { ' ' } else { c })
        .collect()
}

fn valid_stable_session_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    (8..=128).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

/// `sessionEventId(session)` from `notification-events.ts`:
/// `provider:session` when session id is stable, else `provider:pid:startedAt`.
pub fn session_event_id(session: &AiSession) -> String {
    let provider = clean(&session.provider, 32).to_lowercase();
    let stable = clean(&session.session, 128);
    if !provider.is_empty() && valid_stable_session_id(&stable) {
        format!("{provider}:{stable}")
    } else {
        format!("{provider}:{}:{}", session.pid.max(0), session.started_at.max(0))
    }
}

fn to_tracked(session: &AiSession) -> TrackedSession {
    let proj_src = if !session.project.is_empty() {
        session.project.as_str()
    } else if !session.cwd.is_empty() {
        session.cwd.as_str()
    } else {
        "/"
    };
    TrackedSession {
        id: session_event_id(session),
        provider: clean(&session.provider, 32).to_lowercase(),
        pid: session.pid.max(0),
        started_at: session.started_at.max(0),
        session: clean(&session.session, 128),
        project: clean(proj_src, 120),
        topic: clean(&session.topic, 160),
        attention: clean(&session.attention, 24).to_lowercase(),
        attention_reason: clean(&session.attention_reason, 160),
        misses: 0,
        episode: 0,
    }
}

fn attention_event(session: &TrackedSession) -> Option<NotificationEvent> {
    if session.attention.is_empty() {
        return None;
    }
    let crashed = session.attention_reason.to_ascii_lowercase().contains("crash");
    let title = if crashed {
        "Agent crashed"
    } else if session.attention == "blocked" {
        "Agent blocked"
    } else if session.attention == "waiting" {
        "Agent needs your answer"
    } else {
        "Agent ready for review"
    };
    let reason = if session.attention_reason.is_empty() {
        "session needs attention"
    } else {
        session.attention_reason.as_str()
    };
    let attention_key = format!("{}:{}:{}:{reason}", session.provider, session.pid, session.attention);
    Some(NotificationEvent {
        key: format!("attention:{}:{}:{reason}:{}", session.id, session.attention, session.episode),
        provider: session.provider.clone(),
        title: title.into(),
        body: format!("{} · {reason}", session.project),
        urgency: if session.attention == "blocked" { Urgency::Normal } else { Urgency::Low },
        attention_key: Some(attention_key),
    })
}

/// `deriveNotificationEvents(previous, currentSessions)`.
///
/// - Increments `episode` when attention transitions from empty → non-empty so
///   a repeated request hours later notifies again while staying deduped across
///   consecutive polls.
/// - Requires two consecutive missed polls (`misses >= 2`) before emitting
///   `"AI session ended"`, preventing transient `/proc` misses from causing
///   toast storms.
pub fn derive_events(
    previous: &[TrackedSession],
    current_sessions: &[AiSession],
) -> (Vec<NotificationEvent>, Vec<TrackedSession>) {
    let prior: Vec<&TrackedSession> = previous.iter().take(MAX_TRACKED).collect();
    let mut current: Vec<TrackedSession> = current_sessions.iter().take(MAX_TRACKED).map(to_tracked).collect();
    let current_ids: HashSet<String> = current.iter().map(|s| s.id.clone()).collect();
    let prior_by_id: HashMap<&str, &TrackedSession> = prior.iter().map(|s| (s.id.as_str(), *s)).collect();

    let mut events = Vec::new();
    for session in &mut current {
        let before = prior_by_id.get(session.id.as_str()).copied();
        let prev_episode = before.map(|b| b.episode).unwrap_or(0);
        let prev_attention = before.map(|b| clean(&b.attention, 24)).unwrap_or_default();
        session.episode = if !session.attention.is_empty() && prev_attention.is_empty() {
            prev_episode.saturating_add(1)
        } else {
            prev_episode
        };
        if let Some(ev) = attention_event(session) {
            events.push(ev);
        }
    }

    for old in prior {
        if old.id.is_empty() || current_ids.contains(&old.id) {
            continue;
        }
        let misses = old.misses.saturating_add(1);
        if misses < 2 {
            let mut carried = old.clone();
            carried.misses = misses;
            current.push(carried);
        } else {
            let proj = clean(if old.project.is_empty() { "/" } else { &old.project }, 120);
            let topic = clean(&old.topic, 160);
            let body = if topic.is_empty() { proj } else { format!("{proj} · {topic}") };
            events.push(NotificationEvent {
                key: format!("ended:{}:{}", old.id, old.started_at),
                provider: clean(&old.provider, 32).to_lowercase(),
                title: "AI session ended".into(),
                body,
                urgency: Urgency::Low,
                attention_key: None,
            });
        }
    }

    events.truncate(MAX_TRACKED);
    current.truncate(MAX_TRACKED);
    (events, current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_session() -> AiSession {
        AiSession {
            provider: "codex".into(),
            pid: 42,
            started_at: 1000,
            session: "session_12345678".into(),
            project: "atlas".into(),
            topic: "Testing alert transitions".into(),
            ..Default::default()
        }
    }

    #[test]
    fn stable_session_id_and_specific_attention_states() {
        let s = base_session();
        assert_eq!(session_event_id(&s), "codex:session_12345678");

        // Grok Bot stable session id (G9)
        let gb = AiSession { provider: "grok-bot".into(), session: "bot_12345678".into(), ..Default::default() };
        assert_eq!(session_event_id(&gb), "grok-bot:bot_12345678");

        // Unstable/empty session id falls back to provider:pid:startedAt
        let fallback = AiSession { provider: "claude".into(), pid: 99, started_at: 5555, session: "bad!".into(), ..Default::default() };
        assert_eq!(session_event_id(&fallback), "claude:99:5555");

        let mut waiting_s = s.clone();
        waiting_s.attention = "waiting".into();
        waiting_s.attention_reason = "waiting for your permission".into();
        let (events, _) = derive_events(&[], &[waiting_s]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "Agent needs your answer");
        assert_eq!(events[0].provider, "codex");
        assert_eq!(events[0].attention_key.as_deref(), Some("codex:42:waiting:waiting for your permission"));
        assert_eq!(events[0].urgency, Urgency::Low);

        let mut crashed_s = s.clone();
        crashed_s.attention = "blocked".into();
        crashed_s.attention_reason = "session appears to have crashed".into();
        let (events, _) = derive_events(&[], &[crashed_s]);
        assert_eq!(events[0].title, "Agent crashed");
        assert_eq!(events[0].urgency, Urgency::Normal);

        let mut blocked_s = s.clone();
        blocked_s.attention = "blocked".into();
        blocked_s.attention_reason = "2 merge conflicts need resolution".into();
        let (events, _) = derive_events(&[], &[blocked_s]);
        assert_eq!(events[0].title, "Agent blocked");
        assert_eq!(events[0].urgency, Urgency::Normal);

        let mut done_s = s;
        done_s.attention = "done".into();
        done_s.attention_reason = "work appears ready for review".into();
        let (events, _) = derive_events(&[], &[done_s]);
        assert_eq!(events[0].title, "Agent ready for review");
        assert_eq!(events[0].urgency, Urgency::Low);
    }

    #[test]
    fn two_poll_disappearance_rule() {
        let s = base_session();
        let (_, t1) = derive_events(&[], std::slice::from_ref(&s));
        let (e2, t2) = derive_events(&t1, &[]);
        assert!(e2.is_empty());
        assert_eq!(t2.len(), 1);
        assert_eq!(t2[0].misses, 1);

        let (e3, t3) = derive_events(&t2, &[]);
        assert_eq!(e3.len(), 1);
        assert_eq!(e3[0].title, "AI session ended");
        assert_eq!(e3[0].provider, "codex");
        assert_eq!(e3[0].key, "ended:codex:session_12345678:1000");
        assert_eq!(e3[0].body, "atlas · Testing alert transitions");
        assert!(t3.is_empty());
    }

    #[test]
    fn session_returning_after_one_miss_resets_misses() {
        let s = base_session();
        let (_, t1) = derive_events(&[], std::slice::from_ref(&s));
        let (_, t2) = derive_events(&t1, &[]);
        let (e3, t3) = derive_events(&t2, &[s]);
        assert!(e3.is_empty());
        assert_eq!(t3.len(), 1);
        assert_eq!(t3[0].misses, 0);
    }

    #[test]
    fn attention_episodes_increment_after_clearing() {
        let live = |att: &str| {
            vec![AiSession {
                provider: "claude".into(),
                pid: 7,
                started_at: 1,
                session: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
                project: "p".into(),
                attention: att.into(),
                attention_reason: if att.is_empty() { String::new() } else { "waiting for your permission".into() },
                ..Default::default()
            }]
        };
        let (e1, t1) = derive_events(&[], &live("waiting"));
        assert_eq!(e1.len(), 1);
        let (e2, t2) = derive_events(&t1, &live(""));
        assert!(e2.is_empty());
        let (e3, t3) = derive_events(&t2, &live("waiting"));
        assert_eq!(e3.len(), 1);
        assert_ne!(e3[0].key, e1[0].key);
        let (e4, _) = derive_events(&t3, &live("waiting"));
        assert_eq!(e4[0].key, e3[0].key);
    }
}
