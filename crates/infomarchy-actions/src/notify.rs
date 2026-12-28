//! Desktop notifications (`notify-rust` over `zbus`) with the 7-day claim store
//! in `dashboard.json.notificationEvents` (≤256), per-provider mute, quiet
//! hours 22–08, and `attentionMuted` snooze/dismiss. Muted, provider-disabled,
//! or quiet-hours events are skipped **unclaimed** so they can still notify
//! once allowed. Clicking the notification invokes `overlay toggle` via IPC.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::time::Duration;

use infomarchy_core::ipc::{IpcCommand, IpcResponse, Toggle};
use infomarchy_core::notification::Urgency;
use infomarchy_core::settings::MUTE_DISMISSED;
use infomarchy_core::{
    ActionResult, AiSession, DashboardSettings, NotificationEvent, TrackedSession,
};
use notify_rust::{Notification, NotificationResponse, Timeout};

use crate::settings_store::SettingsStore;

/// 7-day notification dedup window (`InfoSettings.qml`).
pub const CLAIM_WINDOW_MS: i64 = 7 * 86_400_000;
/// Maximum dedup key length (`InfoSettings.qml`).
pub const MAX_CLAIM_KEY_LEN: usize = 512;
/// Maximum persisted dedup keys (255 retained + 1 newly claimed = 256).
pub const MAX_CLAIMED_EVENTS: usize = 256;
/// Default snooze duration (10 minutes).
pub const SNOOZE_MS: i64 = 10 * 60 * 1000;
/// Maximum events dispatched per snapshot tick (`Infomarchy.qml`).
pub const MAX_DISPATCH_PER_TICK: usize = 64;
/// Maximum events / tracked sessions returned by [`derive_notification_events`].
pub const MAX_DERIVED_ITEMS: usize = 256;
/// Notification auto-expire timeout in milliseconds (`Infomarchy.qml` `-t 8000`).
pub const NOTIFICATION_TIMEOUT_MS: u32 = 8000;
/// Maximum time a background click-listener waits for user action before exiting.
const ACTION_LISTENER_TTL: Duration = Duration::from_secs(120);

fn clean_str(value: &str, limit: usize) -> String {
    value
        .chars()
        .map(|c| if (c as u32) < 0x20 || c as u32 == 0x7f { ' ' } else { c })
        .take(limit)
        .collect()
}

/// Sanitize text for desktop notifications (`InfoModel.qml` `plainText`).
pub fn plain_text(value: &str, limit: usize) -> String {
    value
        .chars()
        .take(limit)
        .map(|c| match c {
            '<' => '‹',
            '>' => '›',
            '&' => '＆',
            c if (c as u32) < 0x20 || c as u32 == 0x7f => ' ',
            other => other,
        })
        .collect()
}

/// Stable session event identifier (`notification-events.ts` `sessionEventId`).
pub fn session_event_id(session: &AiSession) -> String {
    let provider = clean_str(&session.provider, 32).to_ascii_lowercase();
    let stable = clean_str(&session.session, 128);
    if !provider.is_empty() && crate::session_control::valid_session_id(&stable) {
        format!("{provider}:{stable}")
    } else {
        format!("{provider}:{}:{}", session.pid.max(0), session.started_at.max(0))
    }
}

fn tracked_from_session(s: &AiSession) -> TrackedSession {
    let project_src = if !s.project.is_empty() {
        s.project.as_str()
    } else if !s.cwd.is_empty() {
        s.cwd.as_str()
    } else {
        "/"
    };
    TrackedSession {
        id: session_event_id(s),
        provider: clean_str(&s.provider, 32).to_ascii_lowercase(),
        pid: s.pid.max(0),
        started_at: s.started_at.max(0),
        session: clean_str(&s.session, 128),
        project: clean_str(project_src, 120),
        topic: clean_str(&s.topic, 160),
        attention: clean_str(&s.attention, 24).to_ascii_lowercase(),
        attention_reason: clean_str(&s.attention_reason, 160),
        misses: 0,
        episode: 0,
    }
}

fn build_attention_event(session: &TrackedSession) -> Option<NotificationEvent> {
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

/// Port of `notification-events.ts` `deriveNotificationEvents`:
/// - Bumps `episode` each time attention transitions from clear to set so a
///   repeated request hours later notifies again while steady-state polls
///   produce the same dedup key.
/// - Requires 2 consecutive missed polls (`misses >= 2`) before emitting an
///   `"AI session ended"` event.
pub fn derive_notification_events(
    previous: &[TrackedSession],
    current_sessions: &[AiSession],
) -> (Vec<NotificationEvent>, Vec<TrackedSession>) {
    let prior: Vec<&TrackedSession> = previous.iter().take(MAX_DERIVED_ITEMS).collect();
    let mut current: Vec<TrackedSession> =
        current_sessions.iter().take(MAX_DERIVED_ITEMS).map(tracked_from_session).collect();

    let current_ids: HashSet<String> = current.iter().map(|s| s.id.clone()).collect();
    let prior_by_id: HashMap<&str, &TrackedSession> =
        prior.iter().map(|p| (p.id.as_str(), *p)).collect();

    let mut events = Vec::new();

    for session in &mut current {
        let before = prior_by_id.get(session.id.as_str()).copied();
        let prev_episode = before.map_or(0, |b| b.episode);
        let prev_attention = before.map(|b| clean_str(&b.attention, 24)).unwrap_or_default();
        session.episode = if !session.attention.is_empty() && prev_attention.is_empty() {
            prev_episode.saturating_add(1)
        } else {
            prev_episode
        };
        if let Some(ev) = build_attention_event(session) {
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
            let proj_raw = if old.project.is_empty() { "/" } else { old.project.as_str() };
            let proj = clean_str(proj_raw, 120);
            let topic = clean_str(&old.topic, 160);
            let body = if topic.is_empty() { proj } else { format!("{proj} · {topic}") };
            events.push(NotificationEvent {
                key: format!("ended:{}:{}", old.id, old.started_at),
                provider: clean_str(&old.provider, 32).to_ascii_lowercase(),
                title: "AI session ended".into(),
                body,
                urgency: Urgency::Low,
                attention_key: None,
            });
        }
    }

    events.truncate(MAX_DERIVED_ITEMS);
    current.truncate(MAX_DERIVED_ITEMS);
    (events, current)
}

/// Validate a provider key for `notificationProviders` (`^[a-z0-9_-]{1,32}$`).
pub fn valid_provider_key(provider: &str) -> bool {
    (1..=32).contains(&provider.len())
        && provider
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// True when `attention_key` is visible at `now_ms` (`InfoSettings.qml`
/// `attentionVisible`): `until == 0 || (until > 0 && until <= now_ms)`.
/// A value of `-1` ([`MUTE_DISMISSED`]) is permanently dismissed.
pub fn attention_visible(settings: &DashboardSettings, attention_key: &str, now_ms: i64) -> bool {
    let until = settings.attention_muted.get(attention_key).copied().unwrap_or(0);
    until == 0 || (until > 0 && until <= now_ms)
}

/// Snooze an attention signal for 10 minutes (`SNOOZE_MS`).
pub fn snooze_attention(settings: &mut DashboardSettings, attention_key: &str, now_ms: i64) {
    settings.attention_muted.insert(attention_key.to_owned(), now_ms.saturating_add(SNOOZE_MS));
}

/// Dismiss an attention signal permanently (`-1`).
pub fn dismiss_attention(settings: &mut DashboardSettings, attention_key: &str) {
    settings.attention_muted.insert(attention_key.to_owned(), MUTE_DISMISSED);
}

/// True unless the provider is explicitly set to `false` in `notificationProviders`.
pub fn notification_provider_enabled(settings: &DashboardSettings, provider: &str) -> bool {
    let key = provider.to_ascii_lowercase();
    settings.notification_providers.get(&key).copied().unwrap_or(true)
}

/// True when notifications are globally enabled, allowed for `provider`, and
/// outside quiet hours (`InfoSettings.qml` `notificationsAllowed`).
pub fn notifications_allowed(
    settings: &DashboardSettings,
    provider: &str,
    local_hour: u8,
) -> bool {
    settings.notifications_enabled
        && notification_provider_enabled(settings, provider)
        && !settings.in_quiet_hours(local_hour)
}

/// True when `key` was already claimed within the 7-day window `[now - 7d, now]`.
pub fn is_claimed(settings: &DashboardSettings, key: &str, now_ms: i64) -> bool {
    let Some(&seen_at) = settings.notification_events.get(key) else {
        return false;
    };
    let cutoff = now_ms - CLAIM_WINDOW_MS;
    seen_at > 0 && seen_at >= cutoff && seen_at <= now_ms
}

/// Claim `key` in `settings.notification_events` (`InfoSettings.qml`
/// `claimNotificationEvent`):
/// - Rejects empty keys, keys over 512 chars, or keys already claimed within 7 days.
/// - Rebuilds the map keeping only entries inside `[now - 7d, now]` (key ≤ 512),
///   sorted newest-first, capped to 255 prior entries + the new key (≤ 256 total).
pub fn claim_notification_event(settings: &mut DashboardSettings, key: &str, now_ms: i64) -> bool {
    if key.is_empty() || key.len() > MAX_CLAIM_KEY_LEN || now_ms <= 0 {
        return false;
    }
    if is_claimed(settings, key, now_ms) {
        return false;
    }
    let cutoff = now_ms - CLAIM_WINDOW_MS;
    let mut recent: Vec<(String, i64)> = settings
        .notification_events
        .iter()
        .filter(|(k, at)| {
            k.as_str() != key && k.len() <= MAX_CLAIM_KEY_LEN && **at >= cutoff && **at <= now_ms
        })
        .map(|(k, &at)| (k.clone(), at))
        .collect();
    recent.sort_by_key(|a| std::cmp::Reverse(a.1));
    recent.truncate(MAX_CLAIMED_EVENTS - 1);

    settings.notification_events.clear();
    for (k, at) in recent {
        settings.notification_events.insert(k, at);
    }
    settings.notification_events.insert(key.to_owned(), now_ms);
    true
}

/// Events eligible for delivery right now (unclaimed within 7d, provider
/// enabled, attention not snoozed/dismissed, and outside quiet hours).
/// Pure read-only filter — does not claim keys.
pub fn deliverable<'a>(
    events: &'a [NotificationEvent],
    settings: &DashboardSettings,
    now: i64,
    local_hour: u8,
) -> Vec<&'a NotificationEvent> {
    if !settings.notifications_enabled || settings.in_quiet_hours(local_hour) {
        return Vec::new();
    }
    events
        .iter()
        .take(MAX_DISPATCH_PER_TICK)
        .filter(|e| {
            if let Some(ak) = e.attention_key.as_deref()
                && !attention_visible(settings, ak, now)
            {
                return false;
            }
            if !notification_provider_enabled(settings, &e.provider) {
                return false;
            }
            if e.key.is_empty() || e.key.len() > MAX_CLAIM_KEY_LEN || is_claimed(settings, &e.key, now) {
                return false;
            }
            true
        })
        .collect()
}

/// Invoke `overlay toggle` on the daemon Unix socket (called when a desktop
/// notification is clicked).
pub async fn invoke_overlay_toggle(socket_path: &Path) -> std::io::Result<IpcResponse> {
    crate::ipc::send(socket_path, &IpcCommand::Overlay { op: Toggle::Toggle }).await
}

/// Send one desktop notification via `notify-rust` (`zbus`) with a `"default"`
/// click action that toggles the Infomarchy overlay via IPC.
pub async fn send(title: &str, body: &str, urgency: Urgency) -> ActionResult {
    let summary = plain_text(if title.is_empty() { "Infomarchy" } else { title }, 100);
    let body_text = plain_text(if body.is_empty() { "AI session changed" } else { body }, 240);
    let nr_urgency = match urgency {
        Urgency::Low => notify_rust::Urgency::Low,
        Urgency::Normal => notify_rust::Urgency::Normal,
    };

    let mut notif = Notification::new();
    notif
        .appname("Infomarchy")
        .summary(&summary)
        .body(&body_text)
        .urgency(nr_urgency)
        .timeout(Timeout::Milliseconds(NOTIFICATION_TIMEOUT_MS))
        .action("default", "Open Infomarchy");

    match notif.show_async().await {
        Ok(handle) => {
            // Listen in the background for a click on the notification and
            // toggle the overlay over IPC; bounded by ACTION_LISTENER_TTL so
            // tasks never leak if the server does not emit NotificationClosed.
            let socket_path = infomarchy_core::paths::socket_path();
            tokio::spawn(async move {
                let mut clicked = false;
                let _ = tokio::time::timeout(
                    ACTION_LISTENER_TTL,
                    handle.wait_for_action_async(|resp| {
                        clicked = matches!(resp, NotificationResponse::Default)
                            || matches!(resp, NotificationResponse::Action(a) if a == "default");
                    }),
                )
                .await;
                if clicked && let Err(e) = invoke_overlay_toggle(&socket_path).await {
                    tracing::debug!("notification click IPC overlay toggle failed: {e}");
                }
            });
            ActionResult::ok("notification sent")
        }
        Err(e) => ActionResult::err(format!("notification failed: {e}")),
    }
}

/// Full dispatch pipeline (`Infomarchy.qml` `dispatchNotifications`):
/// checks mute, provider filter, and quiet hours **before** claiming each key
/// (skipped events remain unclaimed!), persists `settings` via `store` when
/// keys are claimed, and sends surviving notifications via `send`.
pub async fn dispatch_events(
    events: &[NotificationEvent],
    settings: &mut DashboardSettings,
    store: Option<&SettingsStore>,
    now_ms: i64,
    local_hour: u8,
    demo_mode: bool,
) -> usize {
    dispatch_events_with(events, settings, store, now_ms, local_hour, demo_mode, |title, body, urg| {
        async move { send(&title, &body, urg).await }
    })
    .await
}

/// Testable version of [`dispatch_events`] with an injectable notification sender.
pub async fn dispatch_events_with<F, Fut>(
    events: &[NotificationEvent],
    settings: &mut DashboardSettings,
    store: Option<&SettingsStore>,
    now_ms: i64,
    local_hour: u8,
    demo_mode: bool,
    mut sender: F,
) -> usize
where
    F: FnMut(String, String, Urgency) -> Fut,
    Fut: Future<Output = ActionResult>,
{
    if demo_mode {
        return 0;
    }
    let mut delivered = 0usize;
    let mut claimed_any = false;
    for event in events.iter().take(MAX_DISPATCH_PER_TICK) {
        // 1. Attention snooze/dismiss check BEFORE claiming
        if let Some(ak) = event.attention_key.as_deref()
            && !attention_visible(settings, ak, now_ms)
        {
            continue;
        }
        // 2. Global + provider + quiet-hours check BEFORE claiming
        if !notifications_allowed(settings, &event.provider, local_hour) {
            continue;
        }
        // 3. 7-day dedup claim
        if !claim_notification_event(settings, &event.key, now_ms) {
            continue;
        }
        claimed_any = true;
        let title = plain_text(
            if event.title.is_empty() { "Infomarchy" } else { &event.title },
            100,
        );
        let body = plain_text(
            if event.body.is_empty() { "AI session changed" } else { &event.body },
            240,
        );
        let _ = sender(title, body, event.urgency).await;
        delivered += 1;
    }
    if claimed_any
        && let Some(s) = store
        && let Err(e) = s.save(settings)
    {
        tracing::warn!("persisting notification claim store failed: {e}");
    }
    delivered
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{IpcRequest, serve};

    fn sample_session() -> AiSession {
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
    fn derive_attention_and_crashed_events() {
        // Test invariants #73, #74, #75
        let base = sample_session();
        assert_eq!(session_event_id(&base), "codex:session_12345678");

        let mut waiting_s = base.clone();
        waiting_s.attention = "waiting".into();
        waiting_s.attention_reason = "waiting for your permission".into();
        let (events, _) = derive_notification_events(&[], &[waiting_s]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "Agent needs your answer");
        assert_eq!(events[0].provider, "codex");
        assert_eq!(
            events[0].attention_key.as_deref(),
            Some("codex:42:waiting:waiting for your permission")
        );
        assert_eq!(events[0].urgency, Urgency::Low);

        let mut crashed_s = base;
        crashed_s.attention = "blocked".into();
        crashed_s.attention_reason = "session appears to have crashed".into();
        let (events, _) = derive_notification_events(&[], &[crashed_s]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "Agent crashed");
        assert_eq!(events[0].urgency, Urgency::Normal);
    }

    #[test]
    fn two_poll_disappearance_and_return_rule() {
        // Test invariants #76 & #77
        let s = sample_session();
        let (_, t1) = derive_notification_events(&[], std::slice::from_ref(&s));
        let (ev_miss1, t_miss1) = derive_notification_events(&t1, &[]);
        assert!(ev_miss1.is_empty());
        assert_eq!(t_miss1[0].misses, 1);

        let (ev_miss2, t_miss2) = derive_notification_events(&t_miss1, &[]);
        assert_eq!(ev_miss2.len(), 1);
        assert_eq!(ev_miss2[0].title, "AI session ended");
        assert_eq!(ev_miss2[0].provider, "codex");
        assert!(t_miss2.is_empty());

        // Present -> missing once -> present again resets misses to 0
        let (ev_ret, t_ret) = derive_notification_events(&t_miss1, &[s]);
        assert!(ev_ret.is_empty());
        assert_eq!(t_ret[0].misses, 0);
    }

    #[test]
    fn attention_episodes_bump_only_after_clearing() {
        // Test invariant #78
        let live = |att: &str| {
            vec![AiSession {
                provider: "claude".into(),
                pid: 7,
                started_at: 1,
                session: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
                project: "p".into(),
                attention: att.into(),
                attention_reason: if att.is_empty() {
                    String::new()
                } else {
                    "waiting for your permission".into()
                },
                ..Default::default()
            }]
        };
        let (e1, t1) = derive_notification_events(&[], &live("waiting"));
        assert_eq!(e1.len(), 1);
        let (e_clr, t_clr) = derive_notification_events(&t1, &live(""));
        assert!(e_clr.is_empty());
        let (e2, t2) = derive_notification_events(&t_clr, &live("waiting"));
        assert_eq!(e2.len(), 1);
        assert_ne!(e2[0].key, e1[0].key);
        let (e3, _) = derive_notification_events(&t2, &live("waiting"));
        assert_eq!(e3[0].key, e2[0].key);
    }

    #[test]
    fn quiet_hours_invariants() {
        // Test invariant #79
        let mut s = DashboardSettings {
            quiet_hours_enabled: true,
            quiet_start_hour: 22,
            quiet_end_hour: 8,
            ..Default::default()
        };
        assert!(s.in_quiet_hours(22));
        assert!(s.in_quiet_hours(7));
        assert!(!s.in_quiet_hours(8));
        assert!(!s.in_quiet_hours(21));

        // start == end -> false
        s.quiet_start_hour = 5;
        s.quiet_end_hour = 5;
        assert!(!s.in_quiet_hours(5));

        // disabled -> false
        s.quiet_hours_enabled = false;
        s.quiet_start_hour = 22;
        s.quiet_end_hour = 8;
        assert!(!s.in_quiet_hours(23));
    }

    #[test]
    fn claim_store_seven_day_window_length_and_256_cap() {
        // Test invariant #80
        let mut s = DashboardSettings::default();
        let t0: i64 = 1_800_000_000_000;
        assert!(claim_notification_event(&mut s, "k1", t0));
        // Same key within 7 days -> false
        assert!(!claim_notification_event(&mut s, "k1", t0 + CLAIM_WINDOW_MS));
        // Same key older than 7 days -> true
        assert!(claim_notification_event(&mut s, "k1", t0 + CLAIM_WINDOW_MS + 1));

        // Key over 512 chars -> false
        let too_long = "x".repeat(513);
        assert!(!claim_notification_event(&mut s, &too_long, t0));
        assert!(!claim_notification_event(&mut s, "", t0));

        // Store capped at 256 (255 newest + new)
        let mut s2 = DashboardSettings::default();
        for i in 0..300_i64 {
            assert!(claim_notification_event(&mut s2, &format!("ev:{i}"), t0 + i * 1000));
        }
        assert_eq!(s2.notification_events.len(), MAX_CLAIMED_EVENTS);
        assert!(!s2.notification_events.contains_key("ev:0"));
        assert!(s2.notification_events.contains_key("ev:299"));
    }

    #[test]
    fn attention_visibility_and_pruning() {
        // Test invariant #82
        let mut s = DashboardSettings::default();
        let now = 10_000_i64;
        assert!(attention_visible(&s, "unseen", now)); // until 0 -> true
        dismiss_attention(&mut s, "dismissed");
        assert!(!attention_visible(&s, "dismissed", now)); // -1 -> false
        snooze_attention(&mut s, "snoozed", now);
        assert!(!attention_visible(&s, "snoozed", now + 1000)); // until > now -> false
        assert!(attention_visible(&s, "snoozed", now + SNOOZE_MS)); // until <= now -> true

        // Prune keeps only until < 0 or until > now
        s.attention_muted.insert("lapsed".into(), now - 1);
        let pruned = s.pruned(now);
        assert!(pruned.attention_muted.contains_key("dismissed"));
        assert!(pruned.attention_muted.contains_key("snoozed"));
        assert!(!pruned.attention_muted.contains_key("lapsed"));
    }

    #[tokio::test]
    async fn muted_and_quiet_events_are_skipped_unclaimed_and_deliver_later() {
        // Test invariant #81
        let d = tempfile::tempdir().unwrap();
        let store = SettingsStore::at(d.path().join("dashboard.json"));
        let mut settings = DashboardSettings {
            notifications_enabled: true,
            quiet_hours_enabled: true,
            quiet_start_hour: 22,
            quiet_end_hour: 8,
            ..Default::default()
        };
        let now = 1_800_000_000_000_i64;
        let ak = "codex:42:waiting:need input";
        let ev = NotificationEvent {
            key: "attention:codex:session_12345678:waiting:need input:1".into(),
            provider: "codex".into(),
            title: "Agent needs your answer".into(),
            body: "atlas · need input".into(),
            urgency: Urgency::Low,
            attention_key: Some(ak.into()),
        };

        // 1. Quiet hours (23:00): skipped WITHOUT claiming
        let mut sent = Vec::new();
        let n = dispatch_events_with(
            std::slice::from_ref(&ev),
            &mut settings,
            Some(&store),
            now,
            23,
            false,
            |t, b, _| {
                sent.push((t, b));
                async { ActionResult::ok("sent") }
            },
        )
        .await;
        assert_eq!(n, 0);
        assert!(sent.is_empty());
        assert!(!settings.notification_events.contains_key(&ev.key));

        // 2. Snoozed during daytime (14:00): still skipped WITHOUT claiming
        snooze_attention(&mut settings, ak, now);
        let n = dispatch_events_with(
            std::slice::from_ref(&ev),
            &mut settings,
            Some(&store),
            now + 60_000,
            14,
            false,
            |t, b, _| {
                sent.push((t, b));
                async { ActionResult::ok("sent") }
            },
        )
        .await;
        assert_eq!(n, 0);
        assert!(!settings.notification_events.contains_key(&ev.key));

        // 3. Once snooze lapses, event delivers and gets claimed + persisted!
        let n = dispatch_events_with(
            std::slice::from_ref(&ev),
            &mut settings,
            Some(&store),
            now + SNOOZE_MS,
            14,
            false,
            |t, b, _| {
                sent.push((t, b));
                async { ActionResult::ok("sent") }
            },
        )
        .await;
        assert_eq!(n, 1);
        assert_eq!(sent.len(), 1);
        assert!(settings.notification_events.contains_key(&ev.key));
        assert!(store.load().notification_events.contains_key(&ev.key));

        // 4. Subsequent poll with same key is deduped
        let n = dispatch_events_with(
            std::slice::from_ref(&ev),
            &mut settings,
            Some(&store),
            now + SNOOZE_MS + 3000,
            14,
            false,
            |t, b, _| {
                sent.push((t, b));
                async { ActionResult::ok("sent") }
            },
        )
        .await;
        assert_eq!(n, 0);
        assert_eq!(sent.len(), 1);
    }

    #[tokio::test]
    async fn deliverable_respects_provider_mute_and_demo_mode_skips_all() {
        let mut settings = DashboardSettings {
            notifications_enabled: true,
            ..Default::default()
        };
        settings.notification_providers.insert("codex".into(), false);
        let now = 1_800_000_000_000_i64;
        let e_codex = NotificationEvent {
            key: "k:codex".into(),
            provider: "codex".into(),
            title: "t".into(),
            body: "b".into(),
            urgency: Urgency::Low,
            attention_key: None,
        };
        let e_claude = NotificationEvent {
            key: "k:claude".into(),
            provider: "claude".into(),
            title: "t".into(),
            body: "b".into(),
            urgency: Urgency::Normal,
            attention_key: None,
        };
        let list = [e_codex, e_claude];
        let ready = deliverable(&list, &settings, now, 12);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].provider, "claude");

        // Demo mode never dispatches and never claims
        let n = dispatch_events_with(&list, &mut settings, None, now, 12, true, |_, _, _| async {
            ActionResult::ok("sent")
        })
        .await;
        assert_eq!(n, 0);
        assert!(settings.notification_events.is_empty());
    }

    #[tokio::test]
    async fn click_action_invokes_overlay_toggle_over_ipc() {
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("infomarchy.sock");
        let (tx, mut rx) = tokio::sync::mpsc::channel::<IpcRequest>(4);
        let sock_srv = sock.clone();
        tokio::spawn(async move {
            let _ = serve(&sock_srv, tx).await;
        });

        let recv_task = tokio::spawn(async move {
            let req = rx.recv().await.unwrap();
            let cmd = req.command.clone();
            let _ = req.reply.send(IpcResponse::ok());
            cmd
        });

        for _ in 0..50 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let resp = invoke_overlay_toggle(&sock).await.unwrap();
        assert!(resp.ok);
        let received = recv_task.await.unwrap();
        assert_eq!(received, IpcCommand::Overlay { op: Toggle::Toggle });
    }
}
