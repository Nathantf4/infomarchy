//! The per-tick pipeline (port of `runCollector()`). Owned by **Group B**;
//! Group A's entry points are called in the order documented in `lib.rs`.

use std::sync::Arc;

use infomarchy_core::{AiState, DashboardSettings, Snapshot};

use crate::context::CollectContext;
use crate::data;
use crate::proc_table::ProcTable;
use crate::sessions;

/// Long-lived collector state (rate baselines, caches, incremental readers).
#[derive(Debug, Default)]
pub struct Engine {
    pub sessions: sessions::SessionsState,
    pub history: data::history::HistoryState,
    pub machine: data::machine::MachineState,
    pub tracked: Vec<infomarchy_core::TrackedSession>,
}

impl Engine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Collect one snapshot for the real user environment.
    pub async fn tick_user(&mut self, settings: Arc<DashboardSettings>) -> Snapshot {
        let procs = tokio::task::spawn_blocking(ProcTable::scan)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let ctx = CollectContext::for_user(infomarchy_core::now_ms(), settings, Arc::new(procs));
        self.tick(&ctx).await
    }

    /// Collect one snapshot with an explicit context. Never fails: every
    /// section degrades to its default.
    pub async fn tick(&mut self, ctx: &CollectContext) -> Snapshot {
        let days = data::heatmap::day_starts(ctx.now, 7);
        let (machine, mut sessions, ollama, github, gitea) = tokio::join!(
            data::machine::collect_machine(ctx, &mut self.machine),
            sessions::collect_sessions(ctx, &mut self.sessions),
            data::local_ai::collect_ollama(ctx),
            data::github::collect_github(ctx, &days),
            data::gitea::collect_gitea(ctx, &days),
        );
        let swarms = data::swarm_board::collect_swarms(ctx);
        let mut history = data::history::collect_history(ctx, &mut self.history);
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
        data::repo_health::attach_repo_state(ctx, &mut sessions).await;
        let (events, tracked) = data::notifications::derive_events(&self.tracked, &sessions);
        self.tracked = tracked;
        data::history::link_recent_to_live(&mut history.recent, &sessions);
        let usage = data::usage::collect_usage(ctx, &history).await;

        Snapshot {
            ts: ctx.now,
            hypr_lua: ctx.hypr_lua,
            host: std::fs::read_to_string("/etc/hostname").ok().map(|h| h.trim().to_owned()).filter(|h| !h.is_empty()),
            user: std::env::var("USER").ok(),
            machine,
            upstairs: data::upstairs::read_upstairs(ctx),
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
                recent_truncated: history.recent.len() > infomarchy_core::snapshot::limits::MAX_RECENT_ROWS,
                recent: history.recent.into_iter().take(infomarchy_core::snapshot::limits::MAX_RECENT_ROWS).collect(),
                swarms,
                sessions,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn empty_home_yields_valid_snapshot() {
        let home = tempfile::tempdir().unwrap();
        let ctx = CollectContext::for_home(home.path().to_path_buf(), 1_798_493_797_552);
        let snap = Engine::new().tick(&ctx).await;
        assert_eq!(snap.ts, 1_798_493_797_552);
        assert_eq!(snap.ai.heatmap.cells.len(), 168);
        assert_eq!(snap.ai.usage_days.len(), 7);
        let back = Snapshot::from_json(&snap.to_json()).unwrap();
        assert_eq!(back, snap);
    }

    #[test]
    fn demo_snapshot_loads() {
        let s = data::demo::demo_snapshot(42);
        assert!(s.demo && s.ts == 42 && !s.ai.sessions.is_empty());
    }
}
