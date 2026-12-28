//! LOCAL AI (`ollamaState()`): `/api/tags`, `/api/ps` on the configured host
//! (`settings.ollama_host` or `http://127.0.0.1:11434`), short timeouts.

use infomarchy_core::LocalAiState;

use crate::context::CollectContext;

pub async fn collect_ollama(ctx: &CollectContext) -> LocalAiState {
    let _ = ctx;
    LocalAiState::default()
}
