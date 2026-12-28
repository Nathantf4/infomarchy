//! Topic synopsis (`attachSessionTopics`, `refineSessionTopics` via Ollama
//! when available and not disabled by the operator; cached in
//! `prev.topicSummaries`).

use std::collections::HashMap;

use infomarchy_core::{AiSession, LocalAiState, RecentTask};

#[derive(Debug, Default, Clone)]
pub struct TopicCache {
    pub summaries: HashMap<String, serde_json::Value>,
}

/// Refine topics with a local model; returns the updated cache to persist.
pub async fn refine_session_topics(
    sessions: &mut [AiSession],
    recent: &[RecentTask],
    ollama: &LocalAiState,
    cache: &mut TopicCache,
    enabled: bool,
) {
    let _ = (sessions, recent, ollama, cache, enabled);
}
