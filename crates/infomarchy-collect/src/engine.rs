//! The per-tick pipeline (port of `runCollector()` in ARCHITECTURE.md §3.1).
//! Owned by Group B2; Group A's entry points (`sessions::*`) and Group B1's
//! (`swarm_board`, `headless_lanes`, `history`, `heatmap`, `usage`) are wired
//! in order. Every stage is infallible (degrades to defaults).

use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use infomarchy_core::machine::PrevState;
use infomarchy_core::{AiSession, AiState, DashboardSettings, Snapshot};
use regex::Regex;

use crate::context::CollectContext;
use crate::data;
use crate::proc_table::ProcTable;
use crate::sessions;

static RE_HYPR_VER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)\.(\d+)").unwrap());

/// Long-lived collector state (rate baselines, caches, incremental readers).
#[derive(Debug, Default)]
pub struct Engine {
    pub sessions: sessions::SessionsState,
    pub history: data::history::HistoryState,
    pub machine: data::machine::MachineState,
    pub tracked: Vec<infomarchy_core::TrackedSession>,
    prev_loaded_instance: Option<String>,
    hypr_lua: Option<bool>,
}

impl Engine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Collect one snapshot for the real user environment (`instance = "rs"`,
    /// persisting `prev-rs.json`, never overwriting QML's `prev-bg.json`).
    pub async fn tick_user(&mut self, settings: Arc<DashboardSettings>) -> Snapshot {
        let procs_fut = tokio::task::spawn_blocking(ProcTable::scan);
        let hypr_cached = self.hypr_lua;
        let (procs_res, hypr_lua) = tokio::join!(procs_fut, async {
            match hypr_cached {
                Some(v) => v,
                None => detect_hypr_lua().await,
            }
        });
        self.hypr_lua = Some(hypr_lua);
        let procs = procs_res.ok().and_then(Result::ok).unwrap_or_default();
        let mut ctx = CollectContext::for_user(infomarchy_core::now_ms(), settings, Arc::new(procs));
        ctx.hypr_lua = hypr_lua;
        self.tick(&ctx).await
    }

    /// Collect one snapshot with an explicit context. Never fails: every
    /// section degrades to its default.
    ///
    /// Overlaps independent slow stages (machine/`nvidia-smi pmon`,
    /// sessions + git repo checks, blocking swarms, blocking history → usage,
    /// Ollama, GitHub, Gitea) in one concurrent fan-out so wall time is
    /// bounded by the single slowest stage.
    pub async fn tick(&mut self, ctx: &CollectContext) -> Snapshot {
        self.ensure_prev_loaded(ctx);

        let days = data::heatmap::day_starts(ctx.now, 7);

        // Extract independent state slices so machine, sessions+repo, swarms,
        // and history->usage all overlap cleanly in parallel.
        let mut ci_by_repo = std::mem::take(&mut self.machine.prev.ci_by_repo);
        let mut hist_state = std::mem::take(&mut self.history);

        let swarms_ctx = ctx.clone();
        let swarms_fut = tokio::task::spawn_blocking(move || data::swarm_board::collect_swarms(&swarms_ctx));

        let hist_ctx = ctx.clone();
        let hist_usage_fut = async {
            let h_ctx = hist_ctx.clone();
            let (mut history, next_state) = tokio::task::spawn_blocking(move || {
                let h = data::history::collect_history(&h_ctx, &mut hist_state);
                (h, hist_state)
            })
            .await
            .unwrap_or_else(|_| (data::history::HistoryOutput::default(), data::history::HistoryState::default()));
            let usage = data::usage::collect_usage(&hist_ctx, &history).await;
            if history.heatmap.cells.len() != infomarchy_core::heatmap::HEATMAP_CELLS {
                history.heatmap.cells.resize(infomarchy_core::heatmap::HEATMAP_CELLS, Default::default());
            }
            (history, next_state, usage)
        };

        let sessions_repo_fut = async {
            let mut sessions = sessions::collect_sessions(ctx, &mut self.sessions).await;
            data::repo_health::attach_repo_state_with_cache(ctx, &mut sessions, &mut ci_by_repo).await;
            sessions
        };

        let (machine, mut sessions, swarms_res, (mut history, next_hist_state, usage), ollama, github, gitea) = tokio::join!(
            data::machine::collect_machine(ctx, &mut self.machine),
            sessions_repo_fut,
            swarms_fut,
            hist_usage_fut,
            data::local_ai::collect_ollama(ctx),
            data::github::collect_github(ctx, &days),
            data::gitea::collect_gitea(ctx, &days),
        );

        self.machine.prev.ci_by_repo = ci_by_repo;
        self.history = next_hist_state;
        let swarms = swarms_res.unwrap_or_default();
        history.providers.ollama = ollama.clone();

        sessions::infer_session_ids_from_recent(&mut sessions, &history.recent);
        data::headless_lanes::attach_headless_activity(ctx, &mut sessions);
        for s in sessions.iter_mut().filter(|s| s.busy) {
            s.attention.clear();
            s.attention_reason.clear();
            s.attention_action.clear();
            s.attention_detail.clear();
        }

        sessions::attach_session_topics(&mut sessions, &history.recent);
        sessions::staleness::attach_staleness(&mut sessions, ctx.now);
        sessions::topics::refine_session_topics(
            &mut sessions,
            &history.recent,
            &ollama,
            &mut self.sessions.topics,
            !ctx.env.skip_topic_refine,
        )
        .await;

        apply_post_repo_attention(&mut sessions);

        let (events, tracked) = data::notifications::derive_events(&self.tracked, &sessions);
        self.tracked = tracked;

        data::history::link_recent_to_live(&mut history.recent, &sessions);
        let week_recent_count = history.recent.iter().filter(|e| e.activity_cell >= 0).count();
        let keep_recent = week_recent_count.clamp(
            infomarchy_core::snapshot::limits::MIN_RECENT_ROWS,
            infomarchy_core::snapshot::limits::MAX_RECENT_ROWS,
        );
        let recent_truncated = history.recent.len() > keep_recent;
        let recent = history.recent.iter().take(keep_recent).cloned().collect();

        let upstairs = data::upstairs::read_upstairs(ctx);

        self.persist_prev(ctx, &sessions);

        Snapshot {
            ts: ctx.now,
            hypr_lua: ctx.hypr_lua,
            host: std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|h| h.trim().to_owned())
                .filter(|h| !h.is_empty()),
            user: std::env::var("USER").ok(),
            machine,
            upstairs,
            demo: false,
            ai: AiState {
                projects: data::repo_health::project_health(&sessions),
                workspaces: data::repo_health::workspace_groups(&sessions),
                attention: sessions.iter().filter(|s| !s.attention.is_empty()).cloned().collect(),
                collisions: data::repo_health::repo_collisions(&sessions),
                events,
                counts: history.counts,
                providers: history.providers,
                usage,
                usage_days: history.usage_days,
                heatmap: history.heatmap,
                github,
                gitea,
                recent_truncated,
                recent,
                swarms,
                sessions,
            },
        }
    }

    fn ensure_prev_loaded(&mut self, ctx: &CollectContext) {
        let key = format!("{}:{}", ctx.state_dir.display(), ctx.instance);
        if self.prev_loaded_instance.as_deref() == Some(key.as_str()) {
            return;
        }
        self.prev_loaded_instance = Some(key);
        let prev_name = prev_file_name(&ctx.instance);
        let path = ctx.state_dir.join(&prev_name);
        if let Some(prev) = read_prev_state(&path) {
            if self.tracked.is_empty() && !prev.session_notifications.is_empty() {
                self.tracked = prev.session_notifications.clone();
            }
            if self.sessions.topics.summaries.is_empty() && !prev.topic_summaries.is_empty() {
                self.sessions.topics.summaries =
                    prev.topic_summaries.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            }
            if self.sessions.session_models.is_empty() && !prev.session_models.is_empty() {
                self.sessions.session_models = prev
                    .session_models
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect();
            }
            if self.sessions.resources.prev_ticks.is_empty() && !prev.agents.is_empty() {
                self.sessions.resources.prev_ticks = prev
                    .agents
                    .iter()
                    .filter_map(|(k, v)| v.as_u64().map(|t| (k.clone(), t)))
                    .collect();
                self.sessions.resources.prev_ts = prev.ts;
            }
            if self.history.opencode_totals.is_none()
                && let Some(obj) = prev.opencode_totals.as_object()
                && let Some(id) = obj.get("identity").and_then(|v| v.as_str())
                && !id.is_empty()
            {
                let prompts = obj.get("prompts").and_then(|v| v.as_u64()).unwrap_or(0);
                let sessions = obj.get("sessions").and_then(|v| v.as_u64()).unwrap_or(0);
                self.history.opencode_totals = Some((id.to_owned(), prompts, sessions));
            }
            self.machine.prev = prev;
        }
    }

    fn persist_prev(&mut self, ctx: &CollectContext, sessions: &[AiSession]) {
        self.machine.prev.ts = ctx.now;
        self.machine.prev.agents = self
            .sessions
            .resources
            .prev_ticks
            .iter()
            .map(|(k, &v)| (k.clone(), serde_json::Value::from(v)))
            .collect();
        self.machine.prev.session_notifications = self.tracked.clone();
        self.machine.prev.topic_summaries = self
            .sessions
            .topics
            .summaries
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.machine.prev.session_models = sessions
            .iter()
            .filter(|s| !s.session.is_empty() && !s.model.is_empty())
            .map(|s| (s.session.clone(), serde_json::Value::String(s.model.clone())))
            .collect();
        if let Some((ref id, prompts, sess_cnt)) = self.history.opencode_totals {
            self.machine.prev.opencode_totals = serde_json::json!({
                "identity": id,
                "prompts": prompts,
                "sessions": sess_cnt,
            });
        }
        let prev_name = prev_file_name(&ctx.instance);
        if let Ok(json) = serde_json::to_string(&self.machine.prev) {
            let _ = crate::util::write_private_state_file(&ctx.state_dir, &prev_name, &json);
        }
    }
}

/// Apply `attention_signal(window.title, git.conflicts)` after repo health
/// attaches `git`: merge conflicts take #1 priority on non-busy sessions;
/// title-based signals fill empty attention without overriding existing
/// Claude registry or Grok Bot attention.
fn apply_post_repo_attention(sessions: &mut [AiSession]) {
    for s in sessions.iter_mut() {
        if s.busy {
            continue;
        }
        let conflicts = s.git.as_ref().map(|g| g.conflicts).unwrap_or(0);
        let title = s.window.as_ref().map(|w| w.title.as_str()).unwrap_or("");
        if conflicts > 0 {
            if let Some(sig) = data::needs_you::attention_signal(title, conflicts) {
                s.attention = sig.state.to_owned();
                s.attention_reason = sig.reason;
                s.attention_action = sig.action.to_owned();
                s.attention_detail = sig.detail;
            }
        } else if s.attention.is_empty()
            && let Some(sig) = data::needs_you::attention_signal(title, 0)
        {
            s.attention = sig.state.to_owned();
            s.attention_reason = sig.reason;
            s.attention_action = sig.action.to_owned();
            s.attention_detail = sig.detail;
        }
    }
}

/// Sanitize instance id (`[^A-Za-z0-9_-]` stripped, <=32 chars, default `"rs"`)
/// into `prev-<id>.json` so Rust never collides with QML's `prev-bg.json`.
pub fn prev_file_name(instance: &str) -> String {
    let clean: String = instance
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(32)
        .collect();
    let id = if clean.is_empty() { "rs" } else { clean.as_str() };
    format!("prev-{id}.json")
}

/// Detect Hyprland >= 0.56 (Lua dispatch syntax) via `hyprctl version -j`.
pub async fn detect_hypr_lua() -> bool {
    let Ok(out) = crate::util::run_cmd(&["hyprctl", "version", "-j"], Duration::from_millis(800)).await else {
        return false;
    };
    parse_hypr_lua_version(&out)
}

/// Parse `hyprctl version -j` JSON: `major > 0 || minor >= 56`.
pub fn parse_hypr_lua_version(json_text: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_text) else { return false };
    let ver = val
        .get("tag")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| val.get("version").and_then(|v| v.as_str()))
        .unwrap_or("");
    let Some(caps) = RE_HYPR_VER.captures(ver) else { return false };
    let major: u32 = caps[1].parse().unwrap_or(0);
    let minor: u32 = caps[2].parse().unwrap_or(0);
    major > 0 || minor >= 56
}

/// Effective last-activity timestamp of a session (`sessionActivityAt` in InfoView.qml:540):
/// `Math.max(activityAt || 0, topicAt || idleSince || startedAt || 0)`.
pub fn session_activity_at(s: &AiSession) -> i64 {
    let fallback = if s.topic_at > 0 {
        s.topic_at
    } else if s.idle_since > 0 {
        s.idle_since
    } else {
        s.started_at
    };
    s.activity_at.max(fallback)
}

/// Quiet predicate matching `InfoView.qml` `sessionIsQuiet`: never hides busy
/// sessions or sessions waiting/blocked on the user. Honors `idleSince`, treats
/// `quiet_minutes == 0` or missing timestamps as quiet, and uses `>=` window.
pub fn session_is_quiet(s: &AiSession, quiet_minutes: u32, now: i64) -> bool {
    if s.busy {
        return false;
    }
    let att = s.attention.to_ascii_lowercase();
    if att == "waiting" || att == "blocked" {
        return false;
    }
    if quiet_minutes == 0 {
        return true;
    }
    let last = session_activity_at(s);
    last <= 0 || now.saturating_sub(last) >= i64::from(quiet_minutes) * 60_000
}

/// Build Nathan's `sessionsSnapshot()` IPC payload (`Infomarchy.qml` line 219):
/// `{ ts, sessions, visibleSessions, swarms, quietMinutes, upstairs }`.
/// Includes `swarms` per ARCHITECTURE.md §5 decision 3.
pub fn sessions_snapshot(snapshot: &Snapshot, settings: &DashboardSettings) -> serde_json::Value {
    let quiet_minutes = settings.session_quiet_minutes;
    let visible: Vec<&AiSession> = if settings.hide_quiet_sessions {
        snapshot
            .ai
            .sessions
            .iter()
            .filter(|s| !session_is_quiet(s, quiet_minutes, snapshot.ts))
            .collect()
    } else {
        snapshot.ai.sessions.iter().collect()
    };
    serde_json::json!({
        "ts": snapshot.ts,
        "sessions": snapshot.ai.sessions,
        "visibleSessions": visible,
        "swarms": snapshot.ai.swarms,
        "quietMinutes": quiet_minutes,
        "upstairs": snapshot.upstairs,
    })
}

fn read_prev_state(path: &Path) -> Option<PrevState> {
    let flags = nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits();
    let file = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 8 * 1024 * 1024 {
        return None;
    }
    let mut buf = Vec::new();
    file.take(8 * 1024 * 1024 + 1).read_to_end(&mut buf).ok()?;
    if buf.len() > 8 * 1024 * 1024 {
        return None;
    }
    let mut val: serde_json::Value = serde_json::from_slice(&buf).ok()?;
    infomarchy_core::snapshot::strip_null_fields(&mut val);
    serde_json::from_value(val).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn empty_home_yields_valid_snapshot_and_persists_prev_file() {
        let home = tempfile::tempdir().unwrap();
        let ctx = CollectContext::for_home(home.path().to_path_buf(), 1_798_493_797_552);
        let mut engine = Engine::new();
        let snap = engine.tick(&ctx).await;
        assert_eq!(snap.ts, 1_798_493_797_552);
        assert_eq!(snap.ai.heatmap.cells.len(), 168);
        assert_eq!(snap.ai.usage_days.len(), 7);
        assert!(ctx.state_dir.join("prev-test.json").exists());
        assert!(!ctx.state_dir.join("prev-bg.json").exists());
        let json = snap.to_json();
        let back = Snapshot::from_json(&json).unwrap();
        assert_eq!(back.ts, snap.ts);
        assert_eq!(back.ai, snap.ai);
        assert_eq!(back.machine.cpu.cores, snap.machine.cpu.cores);
        assert_eq!(back.machine.procs.total, snap.machine.procs.total);
        // Second round-trip through from_json is byte-for-byte stable
        assert_eq!(Snapshot::from_json(&back.to_json()).unwrap(), back);
    }

    #[test]
    fn demo_snapshot_loads() {
        let s = data::demo::demo_snapshot(42);
        assert!(s.demo && s.ts == 42 && !s.ai.sessions.is_empty());
    }

    #[test]
    fn hypr_lua_version_and_prev_file_name() {
        assert!(parse_hypr_lua_version(r#"{"tag":"v0.56.2"}"#));
        assert!(parse_hypr_lua_version(r#"{"version":"1.0.0"}"#));
        assert!(!parse_hypr_lua_version(r#"{"tag":"v0.55.9"}"#));
        assert!(!parse_hypr_lua_version("garbage"));

        assert_eq!(prev_file_name("rs"), "prev-rs.json");
        assert_eq!(prev_file_name("../evil"), "prev-evil.json");
        assert_eq!(prev_file_name(""), "prev-rs.json");
    }

    #[test]
    fn sessions_snapshot_includes_swarms_and_respects_quiet_activity_at() {
        let now = 10_000_000;
        let active_headless = AiSession {
            provider: "claude".into(),
            pid: 10,
            headless: true,
            started_at: now - 3 * 3_600_000,
            activity_at: now - 10 * 60_000, // 10 min ago -> NOT quiet for 60m window!
            ..Default::default()
        };
        let old_idle = AiSession {
            provider: "codex".into(),
            pid: 11,
            started_at: now - 3 * 3_600_000,
            activity_at: now - 2 * 3_600_000, // 2h ago -> quiet
            ..Default::default()
        };
        let old_waiting = AiSession {
            provider: "claude".into(),
            pid: 12,
            started_at: now - 5 * 3_600_000,
            attention: "waiting".into(), // waiting -> never quiet!
            ..Default::default()
        };
        let snap = Snapshot {
            ts: now,
            ai: AiState {
                sessions: vec![active_headless, old_idle, old_waiting],
                ..Default::default()
            },
            ..Default::default()
        };
        let settings = DashboardSettings { session_quiet_minutes: 60, hide_quiet_sessions: true, ..Default::default() };
        let payload = sessions_snapshot(&snap, &settings);
        assert_eq!(payload["ts"], now);
        assert_eq!(payload["quietMinutes"], 60);
        assert!(payload.get("swarms").is_some());
        assert!(payload.get("upstairs").is_some());
        assert_eq!(payload["sessions"].as_array().unwrap().len(), 3);
        let vis = payload["visibleSessions"].as_array().unwrap();
        assert_eq!(vis.len(), 2);
        assert_eq!(vis[0]["pid"], 10);
        assert_eq!(vis[1]["pid"], 12);

        // P2: idleSince fallback when topic_at and activity_at are 0 (InfoView.qml:540)
        let recent_idle_since = AiSession {
            provider: "claude".into(),
            pid: 13,
            started_at: now - 5 * 3_600_000,
            idle_since: now - 15 * 60_000, // 15m ago -> NOT quiet for 60m window
            ..Default::default()
        };
        assert_eq!(session_activity_at(&recent_idle_since), now - 15 * 60_000);
        assert!(!session_is_quiet(&recent_idle_since, 60, now));
        assert!(session_is_quiet(&recent_idle_since, 15, now));
        assert!(session_is_quiet(&recent_idle_since, 0, now));

        // Missing timestamps read as long-idle (quiet)
        let no_ts = AiSession { provider: "codex".into(), pid: 14, ..Default::default() };
        assert!(session_is_quiet(&no_ts, 60, now));
    }
}
