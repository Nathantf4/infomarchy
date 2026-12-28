//! # Group A — live sessions (`collect-sessions` worker owns `sessions/**`
//! and the body of `ProcTable::scan`).
//!
//! Ports collector.ts: `scanProcs`, `providerOf`, `liveSessions`,
//! multiplexer discovery (tmux / herdr / boomux / claude background daemon),
//! Hyprland window mapping, per-tree resource attribution, session-id
//! inference, transcript-tail attention/busy parsing, staleness & zombies,
//! topic synopsis (+ optional Ollama refinement).
//!
//! Entry point used by the engine: [`collect_sessions`]. Post-processing
//! steps that need history data are separate fns the engine calls in order.

pub mod multiplexers;
pub mod procfs;
pub mod providers;
pub mod resources;
pub mod staleness;
pub mod topics;
pub mod transcripts;
pub mod windows;

use infomarchy_core::{AiSession, RecentTask};

use crate::context::CollectContext;

/// Persistent Group A state carried across ticks (topic summaries cache,
/// session-model memory, previous CPU ticks per agent tree).
#[derive(Debug, Default)]
pub struct SessionsState {
    pub resources: resources::ResourceState,
    pub topics: topics::TopicCache,
    /// session id → last known model (`prev.sessionModels`).
    pub session_models: std::collections::HashMap<String, String>,
}

/// Build the live session list (newest `startedAt` first), with hosts,
/// window, resources, git root, attention/busy from transcripts.
/// Sorting/ordering must match `liveSessions()`.
pub async fn collect_sessions(ctx: &CollectContext, state: &mut SessionsState) -> Vec<AiSession> {
    let _ = (ctx, state);
    Vec::new()
}

/// `inferSessionIdsFromRecent`: fill missing session ids from recent prompts.
pub fn infer_session_ids_from_recent(sessions: &mut [AiSession], recent: &[RecentTask]) {
    let _ = (sessions, recent);
}

/// `attachSessionTopics`: topic + topicAt from the newest recent prompt / transcript.
pub fn attach_session_topics(sessions: &mut [AiSession], recent: &[RecentTask]) {
    let _ = (sessions, recent);
}
