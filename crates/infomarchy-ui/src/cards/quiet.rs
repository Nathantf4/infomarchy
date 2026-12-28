//! Quiet-session grouping (UI_SPEC §5.1, `InfoView.qml` parity):
//! - Never groups `busy`, `waiting`, or `blocked` sessions (requests never expire).
//! - Groups `done` past the quiet window, counting them as `N to review`.
//! - Refuses groups of 1 (minimum floor is always ≥ 2).
//! - Places every group at the end in first-appearance provider order so live
//!   cards keep a uniform grid.
//! - Respects `hideQuietSessions`, `sessionQuietMinutes`, and per-provider
//!   `sessionGroups` (default collapsed only for `grok-bot`).

use std::collections::HashMap;

use infomarchy_core::{AiSession, DashboardSettings};

use super::{project_key_session, project_matches_key};

/// One rendered entry in the LIVE AI SESSIONS card: either an individual
/// session or a collapsed quiet group for a provider.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionDisplayItem<'a> {
    Single(&'a AiSession),
    Group(SessionGroup<'a>),
}

/// Collapsed quiet-session group (`sessionGroupRow` in `InfoView.qml`).
#[derive(Debug, Clone, PartialEq)]
pub struct SessionGroup<'a> {
    pub provider: String,
    pub members: Vec<&'a AiSession>,
    /// Representative member that owns the host process counters/window.
    pub owner: &'a AiSession,
    /// Number of grouped members with `attention == "done"` (`N to review`).
    pub review: usize,
    /// Freshest activity timestamp across members.
    pub newest_activity_at: i64,
    /// `"<n> quiet"` label shown in the project slot.
    pub project_label: String,
}

impl<'a> SessionDisplayItem<'a> {
    pub fn is_group(&self) -> bool {
        matches!(self, Self::Group(_))
    }

    pub fn provider(&self) -> &str {
        match self {
            Self::Single(s) => &s.provider,
            Self::Group(g) => &g.provider,
        }
    }

    pub fn primary_session(&self) -> &'a AiSession {
        match self {
            Self::Single(s) => s,
            Self::Group(g) => g.owner,
        }
    }

    pub fn pid(&self) -> i32 {
        self.primary_session().pid
    }
}

/// Full derived session view used by LIVE AI SESSIONS, SWARM BOARD chips, and
/// keyboard J/K navigation.
#[derive(Debug, Clone)]
pub struct SessionListView<'a> {
    /// All sessions matching `project_filter`.
    pub filtered: Vec<&'a AiSession>,
    /// `filtered` after grouping enabled providers' quiet sessions.
    pub display: Vec<SessionDisplayItem<'a>>,
    /// `display` after dropping ungrouped quiet sessions when `hide_quiet_sessions` is on.
    pub visible: Vec<SessionDisplayItem<'a>>,
    /// Number of ungrouped quiet sessions hidden by `hide_quiet_sessions`.
    pub hidden_quiet_count: usize,
    /// Total sessions collapsed into group cards.
    pub grouped_session_count: usize,
    /// Quiet count per lowercased provider (across `filtered`, grouped or not).
    pub quiet_provider_counts: HashMap<String, usize>,
    /// Sorted providers with ≥ 2 quiet sessions (eligible for `▴`/`▾` caret).
    pub groupable_providers: Vec<String>,
    /// Total quiet sessions belonging to `groupable_providers`.
    pub quiet_session_count: usize,
}

impl SessionListView<'_> {
    /// True when the provider's cards should show the `▴`/`▾` grouping caret.
    pub fn provider_toggleable(&self, provider: &str) -> bool {
        let key = provider.to_ascii_lowercase();
        !key.is_empty() && self.groupable_providers.binary_search(&key).is_ok()
    }
}

/// `InfoView.sessionActivityAt`: max of `activityAt` and `(topicAt || idleSince || startedAt)`.
pub fn session_activity_at(session: &AiSession) -> i64 {
    let fallback = if session.topic_at > 0 {
        session.topic_at
    } else if session.idle_since > 0 {
        session.idle_since
    } else {
        session.started_at
    };
    session.activity_at.max(fallback).max(0)
}

/// `InfoView.sessionIsQuiet`:
/// - `busy` → never quiet.
/// - `attention == "waiting" | "blocked"` → never quiet (requests never expire).
/// - `attention == "done"` → falls through to the age test.
/// - `quiet_ms <= 0` → every eligible idle session is quiet.
/// - Missing timestamp (`at == 0`) reads as long-idle (quiet).
pub fn session_is_quiet(session: &AiSession, quiet_ms: i64, now_ms: i64) -> bool {
    if session.busy {
        return false;
    }
    if matches!(session.attention.as_str(), "waiting" | "blocked") {
        return false;
    }
    if quiet_ms <= 0 {
        return true;
    }
    let at = session_activity_at(session);
    at <= 0 || now_ms - at >= quiet_ms
}

/// Build one group row from ≥2 quiet sessions of the same provider.
pub fn session_group_row<'a>(provider: &str, members: Vec<&'a AiSession>) -> SessionGroup<'a> {
    // Prefer the member that carries real process counters (Grok Bot attaches
    // counters to one roster entry and leaves the rest empty/None).
    let owner = members
        .iter()
        .copied()
        .find(|c| {
            c.resources
                .as_ref()
                .is_some_and(|r| r.cpu_pct > 0.0 || r.rss > 0 || r.processes > 0)
        })
        .or_else(|| members.iter().copied().find(|c| c.resources.is_some()))
        .unwrap_or(members[0]);
    let newest_activity_at = members.iter().map(|m| session_activity_at(m)).max().unwrap_or(0);
    let review = members.iter().filter(|m| m.attention == "done").count();
    let project_label = format!("{} quiet", members.len());
    SessionGroup {
        provider: provider.to_owned(),
        members,
        owner,
        review,
        newest_activity_at,
        project_label,
    }
}

/// `InfoView.groupQuietSessions(list, groupedProviders, quietMs, minimum, now)`.
pub fn group_quiet_sessions<'a>(
    list: &[&'a AiSession],
    grouped_providers: &HashMap<String, bool>,
    quiet_ms: i64,
    minimum: usize,
    now_ms: i64,
) -> Vec<SessionDisplayItem<'a>> {
    let floor = minimum.max(2);
    let mut quiet_by_provider: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, s) in list.iter().enumerate() {
        let key = s.provider.to_ascii_lowercase();
        if key.is_empty() || grouped_providers.get(&key).copied() != Some(true) {
            continue;
        }
        if !session_is_quiet(s, quiet_ms, now_ms) {
            continue;
        }
        quiet_by_provider.entry(key).or_default().push(idx);
    }

    let mut result: Vec<SessionDisplayItem<'a>> = Vec::with_capacity(list.len());
    let mut group_order: Vec<String> = Vec::new();
    for (idx, s) in list.iter().enumerate() {
        let key = s.provider.to_ascii_lowercase();
        let Some(indices) = quiet_by_provider.get(&key) else {
            result.push(SessionDisplayItem::Single(s));
            continue;
        };
        if indices.len() < floor {
            result.push(SessionDisplayItem::Single(s));
            continue;
        }
        if !group_order.iter().any(|k| k == &key) {
            group_order.push(key);
        }
        if !indices.contains(&idx) {
            result.push(SessionDisplayItem::Single(s));
        }
    }

    for key in group_order {
        if let Some(indices) = quiet_by_provider.remove(&key) {
            let members: Vec<&'a AiSession> = indices.into_iter().map(|i| list[i]).collect();
            result.push(SessionDisplayItem::Group(session_group_row(&key, members)));
        }
    }
    result
}

/// Compute the complete filtered/grouped/visible session view for a frame.
pub fn build_session_list<'a>(
    all_sessions: &'a [AiSession],
    settings: &DashboardSettings,
    project_filter: Option<&str>,
    now_ms: i64,
) -> SessionListView<'a> {
    let filtered: Vec<&'a AiSession> = all_sessions
        .iter()
        .filter(|s| project_matches_key(project_key_session(s), project_filter))
        .collect();
    let quiet_ms = i64::from(settings.session_quiet_minutes) * 60_000;

    let mut group_state: HashMap<String, bool> = HashMap::new();
    let mut quiet_provider_counts: HashMap<String, usize> = HashMap::new();
    for s in &filtered {
        let key = s.provider.to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        group_state.entry(key.clone()).or_insert_with(|| settings.session_group_collapsed(&key));
        if session_is_quiet(s, quiet_ms, now_ms) {
            *quiet_provider_counts.entry(key).or_insert(0) += 1;
        }
    }

    let display = group_quiet_sessions(&filtered, &group_state, quiet_ms, 2, now_ms);
    let visible: Vec<SessionDisplayItem<'a>> = if settings.hide_quiet_sessions {
        display
            .iter()
            .filter(|item| match item {
                SessionDisplayItem::Group(_) => true,
                SessionDisplayItem::Single(s) => !session_is_quiet(s, quiet_ms, now_ms),
            })
            .cloned()
            .collect()
    } else {
        display.clone()
    };

    let hidden_quiet_count = display.len().saturating_sub(visible.len());
    let grouped_session_count = display
        .iter()
        .map(|item| match item {
            SessionDisplayItem::Group(g) => g.members.len(),
            SessionDisplayItem::Single(_) => 0,
        })
        .sum();
    let mut groupable_providers: Vec<String> = quiet_provider_counts
        .iter()
        .filter(|(_, count)| **count >= 2)
        .map(|(k, _)| k.clone())
        .collect();
    groupable_providers.sort();
    let quiet_session_count = groupable_providers
        .iter()
        .map(|k| quiet_provider_counts.get(k).copied().unwrap_or(0))
        .sum();

    SessionListView {
        filtered,
        display,
        visible,
        hidden_quiet_count,
        grouped_session_count,
        quiet_provider_counts,
        groupable_providers,
        quiet_session_count,
    }
}

/// How many member rows to show inside a grouped card (`InfoView.qml` `memberLimit`).
/// Never hides exactly 1 member (a `"+ 1 more"` line costs the same row).
pub fn member_limit(dense: bool, member_count: usize) -> usize {
    let cap = if dense { 2 } else { 4 };
    if member_count == cap + 1 { cap + 1 } else { cap }
}

/// Validate a provider key before persisting it in `sessionGroups`.
pub fn is_valid_provider_key(provider: &str) -> bool {
    let key = provider.to_ascii_lowercase();
    (1..=32).contains(&key.len())
        && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Split sessions into `(visible, quiet)` per settings (called by `shell` for
/// `IpcCommand::SessionsSnapshot`).
pub fn partition<'a>(
    sessions: &'a [AiSession],
    settings: &DashboardSettings,
    now: i64,
) -> (Vec<&'a AiSession>, Vec<&'a AiSession>) {
    let quiet_ms = i64::from(settings.session_quiet_minutes) * 60_000;
    sessions.iter().partition(|s| {
        !settings.hide_quiet_sessions || !session_is_quiet(s, quiet_ms, now)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::session::{SessionResources, WindowRef};

    const NOW: i64 = 1_700_000_000_000;
    const HOUR: i64 = 3_600_000;

    fn bot(project: &str, ago_ms: i64) -> AiSession {
        AiSession {
            provider: "grok-bot".into(),
            name: "Grok Bot".into(),
            project: project.into(),
            pid: 4242,
            topic_at: NOW - ago_ms,
            ..Default::default()
        }
    }

    fn claude(project: &str, ago_ms: i64, pid: i32) -> AiSession {
        AiSession {
            provider: "claude".into(),
            name: "claude".into(),
            project: project.into(),
            pid,
            topic_at: NOW - ago_ms,
            ..Default::default()
        }
    }

    fn grouped_map(providers: &[(&str, bool)]) -> HashMap<String, bool> {
        providers.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
    }

    #[test]
    fn groups_quiet_sessions_at_end_in_first_appearance_order() {
        let rows = [
            claude("api", 9 * HOUR, 1),
            bot("news", 9 * HOUR),
            claude("web", 9 * HOUR, 2),
            bot("recipes", 9 * HOUR),
            bot("live", 1_000),
        ];
        let refs: Vec<&AiSession> = rows.iter().collect();
        let out = group_quiet_sessions(&refs, &grouped_map(&[("grok-bot", true), ("claude", true)]), HOUR, 2, NOW);
        let labels: Vec<String> = out
            .iter()
            .map(|item| match item {
                SessionDisplayItem::Single(s) => s.project.clone(),
                SessionDisplayItem::Group(g) => format!("GROUP:{}", g.provider),
            })
            .collect();
        assert_eq!(labels, ["live", "GROUP:claude", "GROUP:grok-bot"]);
    }

    #[test]
    fn requests_never_group_but_stale_done_does_with_review_count() {
        let mut asking = bot("asking", 400 * HOUR);
        asking.attention = "waiting".into();
        let mut broken = bot("broken", 400 * HOUR);
        broken.attention = "blocked".into();
        let mut stale_unread = bot("stale-unread", 400 * HOUR);
        stale_unread.attention = "done".into();
        let mut fresh_unread = bot("fresh-unread", 60_000);
        fresh_unread.attention = "done".into();
        let mut working = bot("working", 400 * HOUR);
        working.busy = true;

        let rows = [bot("news", 9 * HOUR), asking, broken, stale_unread, fresh_unread, working, bot("recipes", 9 * HOUR)];
        let refs: Vec<&AiSession> = rows.iter().collect();
        let out = group_quiet_sessions(&refs, &grouped_map(&[("grok-bot", true)]), HOUR, 2, NOW);
        let labels: Vec<&str> = out
            .iter()
            .map(|item| match item {
                SessionDisplayItem::Single(s) => s.project.as_str(),
                SessionDisplayItem::Group(_) => "GROUP",
            })
            .collect();
        assert_eq!(labels, ["asking", "broken", "fresh-unread", "working", "GROUP"]);
        match &out[4] {
            SessionDisplayItem::Group(g) => {
                let names: Vec<&str> = g.members.iter().map(|m| m.project.as_str()).collect();
                assert_eq!(names, ["news", "stale-unread", "recipes"]);
                assert_eq!(g.review, 1);
                assert_eq!(g.project_label, "3 quiet");
            }
            _ => panic!("expected group"),
        }
    }

    #[test]
    fn refuses_group_of_one_even_with_low_minimum() {
        let rows = [bot("news", 9 * HOUR), bot("live", 60_000)];
        let refs: Vec<&AiSession> = rows.iter().collect();
        let g = grouped_map(&[("grok-bot", true)]);
        for min in [0, 1, 2] {
            let out = group_quiet_sessions(&refs, &g, HOUR, min, NOW);
            assert_eq!(out.len(), 2);
            assert!(out.iter().all(|x| !x.is_group()));
        }
    }

    #[test]
    fn zero_window_groups_all_idle_except_requests() {
        let mut asking = bot("asking", 1_000);
        asking.attention = "waiting".into();
        let rows = [bot("news", 1_000), bot("recipes", 2_000), asking];
        let refs: Vec<&AiSession> = rows.iter().collect();
        let out = group_quiet_sessions(&refs, &grouped_map(&[("grok-bot", true)]), 0, 2, NOW);
        assert_eq!(out.len(), 2);
        assert!(!out[0].is_group());
        assert_eq!(out[0].primary_session().project, "asking");
        assert!(out[1].is_group());
    }

    #[test]
    fn group_picks_owner_with_real_resources_and_newest_activity() {
        let idle = bot("news", 9 * HOUR);
        let mut owner = bot("recipes", 4 * HOUR);
        owner.resources = Some(SessionResources { cpu_pct: 12.5, rss: 900, processes: 14, gpu_memory: None });
        owner.window = Some(WindowRef { address: "0xabc".into(), title: "Grok Bot".into(), class: String::new(), workspace: 3 });
        owner.uptime_sec = 7200.0;
        owner.session = "bot-recipes".into();

        let rows = [idle, owner];
        let refs: Vec<&AiSession> = rows.iter().collect();
        let out = group_quiet_sessions(&refs, &grouped_map(&[("grok-bot", true)]), HOUR, 2, NOW);
        assert_eq!(out.len(), 1);
        match &out[0] {
            SessionDisplayItem::Group(g) => {
                assert_eq!(g.owner.project, "recipes");
                assert_eq!(g.owner.resources.as_ref().unwrap().cpu_pct, 12.5);
                assert_eq!(g.newest_activity_at, NOW - 4 * HOUR);
            }
            _ => panic!("expected group"),
        }
    }

    #[test]
    fn activity_fallback_and_missing_timestamp_is_quiet() {
        let s = AiSession { topic_at: 3, idle_since: 2, started_at: 1, ..Default::default() };
        assert_eq!(session_activity_at(&s), 3);
        let s2 = AiSession { idle_since: 2, started_at: 1, ..Default::default() };
        assert_eq!(session_activity_at(&s2), 2);
        let s3 = AiSession { started_at: 1, ..Default::default() };
        assert_eq!(session_activity_at(&s3), 1);
        let s4 = AiSession { activity_at: 10, topic_at: 3, ..Default::default() };
        assert_eq!(session_activity_at(&s4), 10);
        let bare = AiSession { provider: "grok-bot".into(), ..Default::default() };
        assert!(session_is_quiet(&bare, HOUR, NOW));
    }

    #[test]
    fn hide_quiet_keeps_grouped_cards_and_counts_hidden_singles() {
        let rows = [
            bot("news", 9 * HOUR),
            bot("recipes", 9 * HOUR),
            claude("old", 9 * HOUR, 10),
            claude("active", 60_000, 11),
        ];
        let settings = DashboardSettings::default(); // grok-bot grouped, hide_quiet = true, 60m
        let view = build_session_list(&rows, &settings, None, NOW);
        assert_eq!(view.filtered.len(), 4);
        assert_eq!(view.display.len(), 3); // claude old, claude active, grok-bot group
        assert_eq!(view.visible.len(), 2); // claude active + grok-bot group
        assert_eq!(view.hidden_quiet_count, 1);
        assert_eq!(view.grouped_session_count, 2);
        assert_eq!(view.groupable_providers, ["grok-bot"]);
        assert!(view.provider_toggleable("grok-bot"));
        assert!(!view.provider_toggleable("claude"));
    }

    #[test]
    fn member_limit_never_hides_exactly_one() {
        assert_eq!(member_limit(true, 2), 2);
        assert_eq!(member_limit(true, 3), 3);
        assert_eq!(member_limit(true, 8), 2);
        assert_eq!(member_limit(false, 5), 5);
        assert_eq!(member_limit(false, 10), 4);
    }

    #[test]
    fn provider_key_validation() {
        assert!(is_valid_provider_key("grok-bot"));
        assert!(is_valid_provider_key("GROK_1"));
        assert!(!is_valid_provider_key(""));
        assert!(!is_valid_provider_key("has space"));
        assert!(!is_valid_provider_key("../etc"));
        assert!(!is_valid_provider_key(&"x".repeat(33)));
    }
}
