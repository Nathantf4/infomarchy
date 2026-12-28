//! NEXT ACTIONS derivation (`ai-ops.ts`): `attentionSignal` / `attentionState`,
//! plus `NeedsYouSignal` / `NeedsYouSummary` derivation from snapshot +
//! `DashboardSettings` (snooze/dismiss via `attentionMuted`).

use std::sync::LazyLock;

use infomarchy_core::needs_you::{NeedsYouSignal, NeedsYouSummary, SignalKind};
use infomarchy_core::{AiSession, DashboardSettings, Snapshot};
use regex::Regex;

/// `AttentionSignal` from `ai-ops.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionSignal {
    pub state: &'static str,
    pub reason: String,
    pub action: &'static str,
    pub detail: String,
}

static RE_CRASHED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(crashed|crash)\b").unwrap());
static RE_DENIED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(denied|permission denied)\b").unwrap());
static RE_FAILED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(failed|failure|blocked|conflict)\b").unwrap());
static RE_ERROR_COLON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\berror\s*:").unwrap());
static RE_PERMISSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(permission|approve|approval)\b").unwrap());
static RE_CONFIRM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(confirm|confirmation)\b").unwrap());
static RE_QUESTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(question|answer|input required|needs input)\b").unwrap());
static RE_WAITING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bwaiting\b").unwrap());
static RE_DONE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)✅|\b(done|complete|completed|finished|ready for review)\b").unwrap());
static RE_CI_FAILING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)failure|failed|cancelled|timed_out|action_required").unwrap());

fn clean_detail(title: &str) -> String {
    let scrubbed: String = title
        .chars()
        .map(|c| if (c as u32) < 0x20 || c as u32 == 0x7f { ' ' } else { c })
        .collect();
    let collapsed = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(180).collect::<String>().trim().to_owned()
}

/// Exact port of `attentionSignal(title, conflicts = 0)` from `ai-ops.ts`.
/// Rules are evaluated in priority order (first match wins).
pub fn attention_signal(title: &str, conflicts: u32) -> Option<AttentionSignal> {
    let detail = clean_detail(title);
    if conflicts > 0 {
        let plural = if conflicts == 1 { "" } else { "s" };
        return Some(AttentionSignal {
            state: "blocked",
            reason: format!("{conflicts} merge conflict{plural} need resolution"),
            action: "resolve",
            detail,
        });
    }
    if RE_CRASHED.is_match(&detail) {
        return Some(AttentionSignal {
            state: "blocked",
            reason: "session appears to have crashed".into(),
            action: "resolve",
            detail,
        });
    }
    if RE_DENIED.is_match(&detail) {
        return Some(AttentionSignal {
            state: "blocked",
            reason: "an operation was denied".into(),
            action: "resolve",
            detail,
        });
    }
    if RE_FAILED.is_match(&detail) || RE_ERROR_COLON.is_match(&detail) {
        return Some(AttentionSignal {
            state: "blocked",
            reason: "session reports a failure".into(),
            action: "resolve",
            detail,
        });
    }
    if RE_PERMISSION.is_match(&detail) {
        return Some(AttentionSignal {
            state: "waiting",
            reason: "waiting for your permission".into(),
            action: "answer",
            detail,
        });
    }
    if RE_CONFIRM.is_match(&detail) {
        return Some(AttentionSignal {
            state: "waiting",
            reason: "waiting for your confirmation".into(),
            action: "answer",
            detail,
        });
    }
    if RE_QUESTION.is_match(&detail) {
        return Some(AttentionSignal {
            state: "waiting",
            reason: "waiting for your answer".into(),
            action: "answer",
            detail,
        });
    }
    if RE_WAITING.is_match(&detail) {
        return Some(AttentionSignal {
            state: "waiting",
            reason: "session is waiting for input".into(),
            action: "answer",
            detail,
        });
    }
    if RE_DONE.is_match(&detail) {
        return Some(AttentionSignal {
            state: "done",
            reason: "work appears ready for review".into(),
            action: "review",
            detail,
        });
    }
    None
}

/// `attentionState(title, conflicts = 0)` → `"blocked" | "waiting" | "done" | ""`.
pub fn attention_state(title: &str, conflicts: u32) -> &'static str {
    attention_signal(title, conflicts).map(|s| s.state).unwrap_or("")
}

/// Stable snooze/dismiss key matching `notification-events.ts` and `InfoView.qml`:
/// `"{provider}:{pid}:{attention}:{reason}"`.
pub fn attention_key(session: &AiSession) -> String {
    let provider = session.provider.to_lowercase();
    let attention = session.attention.to_lowercase();
    let reason = if session.attention_reason.is_empty() {
        "session needs attention"
    } else {
        session.attention_reason.as_str()
    };
    format!("{provider}:{}:{attention}:{reason}", session.pid.max(0))
}

/// `InfoSettings.attentionVisible(key, now)`: visible unless dismissed (`< 0`)
/// or snoozed past `now`.
pub fn attention_visible(settings: &DashboardSettings, key: &str, now_ms: i64) -> bool {
    let until = settings.attention_muted.get(key).copied().unwrap_or(0);
    until == 0 || (until > 0 && until <= now_ms)
}

/// Derive all actionable NEXT ACTIONS signals from a snapshot + settings,
/// filtering out snoozed/dismissed items via `settings.attention_muted`.
pub fn derive_signals(snapshot: &Snapshot, settings: &DashboardSettings) -> Vec<NeedsYouSignal> {
    let now = snapshot.ts;
    let mut signals: Vec<NeedsYouSignal> = Vec::new();

    // 1. Live session attention signals (blocked, crashed, conflicts, waiting, done/review)
    let attn_source: &[AiSession] = if !snapshot.ai.attention.is_empty() {
        &snapshot.ai.attention
    } else {
        &snapshot.ai.sessions
    };
    for s in attn_source {
        if s.attention.is_empty() {
            continue;
        }
        let key = attention_key(s);
        if !attention_visible(settings, &key, now) {
            continue;
        }
        let att_lower = s.attention.to_lowercase();
        let reason_lower = s.attention_reason.to_lowercase();
        let (kind, priority) = if reason_lower.contains("crash") || att_lower == "crashed" {
            (SignalKind::Crashed, 100)
        } else if reason_lower.contains("merge conflict") || s.git.as_ref().is_some_and(|g| g.conflicts > 0) {
            (SignalKind::Conflict, 95)
        } else if att_lower == "blocked" {
            (SignalKind::Blocked, 90)
        } else if att_lower == "waiting" {
            (SignalKind::Waiting, 80)
        } else {
            (SignalKind::Review, 60)
        };
        let title = if !s.attention_reason.is_empty() {
            s.attention_reason.clone()
        } else {
            match kind {
                SignalKind::Crashed => "session appears to have crashed".into(),
                SignalKind::Conflict => "merge conflicts need resolution".into(),
                SignalKind::Blocked => "session is blocked".into(),
                SignalKind::Waiting => "waiting for your answer".into(),
                _ => "work appears ready for review".into(),
            }
        };
        let detail = if !s.attention_detail.is_empty() {
            s.attention_detail.clone()
        } else if !s.topic.is_empty() {
            s.topic.clone()
        } else {
            s.project.clone()
        };
        let action = if !s.attention_action.is_empty() {
            s.attention_action.clone()
        } else {
            match kind {
                SignalKind::Waiting => "answer".into(),
                SignalKind::Review => "review".into(),
                _ => "focus".into(),
            }
        };
        let since = [s.idle_since, s.topic_at, s.activity_at, s.started_at].into_iter().max().filter(|&t| t > 0);
        signals.push(NeedsYouSignal {
            key,
            kind,
            priority,
            provider: s.provider.clone(),
            pid: Some(s.pid),
            project: s.project.clone(),
            repo: s.repo_root.clone(),
            title,
            detail,
            action,
            since,
            address: s.window.as_ref().map(|w| w.address.clone()).filter(|a| !a.is_empty()),
        });
    }

    // 2. Stalled swarms (monitor posted [stall] after last team post)
    for swarm in &snapshot.ai.swarms.live {
        if !swarm.stalled {
            continue;
        }
        let key = format!("swarm-stall:{}:{}", swarm.id, swarm.head);
        if !attention_visible(settings, &key, now) {
            continue;
        }
        signals.push(NeedsYouSignal {
            key,
            kind: SignalKind::SwarmStalled,
            priority: 85,
            provider: "agy".into(),
            pid: swarm.session_pid,
            project: swarm.title.clone(),
            repo: String::new(),
            title: "swarm stalled".into(),
            detail: swarm.goal.clone(),
            action: "focus".into(),
            since: swarm.last_activity_at,
            address: None,
        });
    }

    // 3. Failing CI on active repos
    for proj in &snapshot.ai.projects {
        let Some(ci) = &proj.ci else { continue };
        if !RE_CI_FAILING.is_match(&ci.state) {
            continue;
        }
        let key = format!("ci:{}:{}", proj.key, ci.head_sha);
        if !attention_visible(settings, &key, now) {
            continue;
        }
        let first_agent = proj.agents.first();
        signals.push(NeedsYouSignal {
            key,
            kind: SignalKind::CiFailing,
            priority: 70,
            provider: proj.provider.clone(),
            pid: first_agent.map(|a| a.pid),
            project: proj.project.clone(),
            repo: proj.repo_root.clone(),
            title: format!("CI {}", ci.state),
            detail: if ci.name.is_empty() { proj.project.clone() } else { ci.name.clone() },
            action: "open".into(),
            since: (ci.checked_at > 0).then_some(ci.checked_at),
            address: first_agent.and_then(|a| a.window.as_ref()).map(|w| w.address.clone()).filter(|a| !a.is_empty()),
        });
    }

    // 4. Shared repo collisions (>1 live agent in the same repo)
    for col in &snapshot.ai.collisions {
        let key = format!("shared:{}", col.repo);
        if !attention_visible(settings, &key, now) {
            continue;
        }
        let providers: Vec<&str> = col.agents.iter().map(|a| a.provider.as_str()).collect();
        signals.push(NeedsYouSignal {
            key,
            kind: SignalKind::SharedRepo,
            priority: 50,
            provider: col.agents.first().map(|a| a.provider.clone()).unwrap_or_default(),
            pid: col.agents.first().map(|a| a.pid),
            project: col.project.clone(),
            repo: col.repo.clone(),
            title: format!("{} agents sharing repo", col.agents.len()),
            detail: providers.join(" · "),
            action: "focus".into(),
            since: None,
            address: None,
        });
    }

    // 5. Usage limits forecasted to exceed 100% before reset
    for (prov_id, usage) in &snapshot.ai.usage {
        for lim in &usage.limits {
            if let Some(f) = lim.forecast
                && f > 1.0
            {
                let label = if !lim.label.is_empty() { &lim.label } else { &lim.title };
                let key = format!("limit:{prov_id}:{label}");
                if !attention_visible(settings, &key, now) {
                    continue;
                }
                signals.push(NeedsYouSignal {
                    key,
                    kind: SignalKind::LimitForecast,
                    priority: 40,
                    provider: prov_id.clone(),
                    pid: None,
                    project: if usage.name.is_empty() { prov_id.clone() } else { usage.name.clone() },
                    repo: String::new(),
                    title: format!("{label} limit forecast {:.0}%", f * 100.0),
                    detail: format!("currently {:.0}% used", lim.percent * 100.0),
                    action: "open".into(),
                    since: None,
                    address: None,
                });
            }
        }
    }

    signals.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| b.since.cmp(&a.since))
            .then_with(|| a.key.cmp(&b.key))
    });
    signals
}

/// Derive full [`NeedsYouSummary`] including header chip states.
pub fn derive_summary(snapshot: &Snapshot, settings: &DashboardSettings) -> NeedsYouSummary {
    NeedsYouSummary {
        signals: derive_signals(snapshot, settings),
        shared_repos: snapshot.ai.collisions.len() as u32,
        alerts_enabled: settings.notifications_enabled,
        quiet_hours: settings.quiet_hours_enabled.then_some((settings.quiet_start_hour, settings.quiet_end_hour)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::repo::{AgentRef, RepoCollision, RepoHealth};
    use infomarchy_core::session::{CiState, WindowRef};
    use infomarchy_core::swarm::Swarm;
    use infomarchy_core::usage::{ProviderUsage, UsageLimit};

    #[test]
    fn attention_signal_prioritizes_blocked_waiting_and_done() {
        assert_eq!(attention_state("Permission required to continue", 0), "waiting");
        assert_eq!(attention_state("✅ Ready for review", 0), "done");
        assert_eq!(attention_state("working", 1), "blocked");
        assert_eq!(
            attention_signal("Confirmation required", 0),
            Some(AttentionSignal {
                state: "waiting",
                reason: "waiting for your confirmation".into(),
                action: "answer",
                detail: "Confirmation required".into(),
            })
        );
        assert_eq!(
            attention_signal("working", 2),
            Some(AttentionSignal {
                state: "blocked",
                reason: "2 merge conflicts need resolution".into(),
                action: "resolve",
                detail: "working".into(),
            })
        );
        assert_eq!(
            attention_signal("working", 1).unwrap().reason,
            "1 merge conflict need resolution"
        );
        assert_eq!(attention_signal("✅ Ready for review", 0).unwrap().action, "review");
        assert_eq!(attention_signal("Implement error handling", 0), None);
        assert_eq!(attention_signal("Error: build stopped", 0).unwrap().state, "blocked");
        assert_eq!(attention_signal("actively editing files", 0), None);
        assert_eq!(attention_signal("session crashed unexpectedly", 0).unwrap().reason, "session appears to have crashed");
        assert_eq!(attention_signal("permission denied on /etc", 0).unwrap().state, "blocked");
        assert_eq!(attention_signal("needs input from operator", 0).unwrap().action, "answer");
        assert_eq!(attention_signal("waiting for response", 0).unwrap().reason, "session is waiting for input");
    }

    #[test]
    fn derive_signals_combines_sources_and_respects_mute() {
        let mut snap = Snapshot { ts: 10_000, ..Default::default() };
        let s = AiSession {
            provider: "claude".into(),
            pid: 42,
            project: "orbit".into(),
            repo_root: "~/Code/orbit".into(),
            attention: "waiting".into(),
            attention_reason: "waiting for your permission".into(),
            attention_action: "answer".into(),
            attention_detail: "Approve bash?".into(),
            window: Some(WindowRef { address: "0xabc".into(), ..Default::default() }),
            ..Default::default()
        };
        snap.ai.attention.push(s.clone());
        snap.ai.collisions.push(RepoCollision {
            repo: "~/Code/orbit".into(),
            project: "orbit".into(),
            agents: vec![
                AgentRef { provider: "claude".into(), pid: 42, ..Default::default() },
                AgentRef { provider: "codex".into(), pid: 43, ..Default::default() },
            ],
        });
        snap.ai.projects.push(RepoHealth {
            key: "~/Code/beacon".into(),
            project: "beacon".into(),
            repo_root: "~/Code/beacon".into(),
            provider: "opencode".into(),
            ci: Some(CiState { state: "failure".into(), name: "qml-check".into(), head_sha: "abc1234".into(), ..Default::default() }),
            ..Default::default()
        });
        snap.ai.swarms.live.push(Swarm {
            id: "sw-1".into(),
            title: "Wave 2".into(),
            goal: "Ship Rust port".into(),
            head: 28,
            stalled: true,
            ..Default::default()
        });
        snap.ai.usage.insert(
            "claude".into(),
            ProviderUsage {
                name: "Claude".into(),
                limits: vec![UsageLimit { label: "SESSION".into(), percent: 0.7, forecast: Some(1.35), ..Default::default() }],
                ..Default::default()
            },
        );

        let mut settings = DashboardSettings::default();
        let all = derive_signals(&snap, &settings);
        let kinds: Vec<SignalKind> = all.iter().map(|sig| sig.kind).collect();
        assert_eq!(
            kinds,
            vec![
                SignalKind::SwarmStalled,
                SignalKind::Waiting,
                SignalKind::CiFailing,
                SignalKind::SharedRepo,
                SignalKind::LimitForecast,
            ]
        );

        // Snooze active until 20_000 hides waiting signal
        let wait_key = attention_key(&s);
        settings.attention_muted.insert(wait_key.clone(), 20_000);
        let snoozed = derive_signals(&snap, &settings);
        assert!(!snoozed.iter().any(|sig| sig.key == wait_key));

        // Snooze expired (until == 10_000 <= now) shows waiting signal again
        settings.attention_muted.insert(wait_key.clone(), 10_000);
        assert!(derive_signals(&snap, &settings).iter().any(|sig| sig.key == wait_key));

        // Dismissed (-1) stays hidden
        settings.attention_muted.insert(wait_key.clone(), -1);
        assert!(!derive_signals(&snap, &settings).iter().any(|sig| sig.key == wait_key));
    }
}
