//! `snapshot.ai.counts` and `snapshot.ai.providers` (per-provider history
//! detail), including LOCAL AI (Ollama).

use serde::{Deserialize, Serialize};

use crate::serde_util::null_default;
use crate::EpochMs;

/// Prompt counts for one provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderCount {
    pub today: u64,
    pub week: u64,
    pub total: u64,
}

/// `snapshot.ai.providers`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProvidersState {
    #[serde(deserialize_with = "null_default")]
    pub claude: ProviderHistory,
    #[serde(deserialize_with = "null_default")]
    pub codex: ProviderHistory,
    #[serde(deserialize_with = "null_default")]
    pub grok: ProviderHistory,
    #[serde(deserialize_with = "null_default")]
    pub grok_bot: GrokBotState,
    #[serde(deserialize_with = "null_default")]
    pub opencode: ProviderHistory,
    #[serde(deserialize_with = "null_default")]
    pub pi: ProviderHistory,
    #[serde(deserialize_with = "null_default")]
    pub hermes: ProviderHistory,
    #[serde(deserialize_with = "null_default")]
    pub kimi: ProviderHistory,
    #[serde(deserialize_with = "null_default")]
    pub cursor: ProviderHistory,
    #[serde(deserialize_with = "null_default")]
    pub ollama: LocalAiState,
}

/// Generic history summary. Fields absent for a provider stay `None`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderHistory {
    pub present: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions: Option<u64>,
    /// Codex recent threads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<Vec<CodexThread>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_count: Option<u64>,
    /// Grok: session ids currently active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexThread {
    pub id: String,
    pub name: String,
    pub updated_at: EpochMs,
}

/// Grok Bot roster (`grokBotHistory()`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GrokBotState {
    pub present: bool,
    pub sessions: u64,
    pub unread: u64,
    pub awaiting: u64,
    pub selected: String,
    #[serde(deserialize_with = "null_default")]
    pub bots: Vec<GrokBotEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GrokBotEntry {
    pub id: String,
    pub name: String,
    pub last_text: String,
    pub unread: u64,
    pub awaiting: bool,
    pub updated_at: EpochMs,
    pub hidden: bool,
}

/// LOCAL AI card — Ollama state (`ollamaState()`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalAiState {
    /// `ollama` binary / service installed.
    pub present: bool,
    /// API reachable.
    pub up: bool,
    /// Models currently resident (`/api/ps`).
    #[serde(deserialize_with = "null_default")]
    pub loaded: Vec<LoadedModel>,
    /// Installed models (`/api/tags`).
    #[serde(deserialize_with = "null_default")]
    pub models: Vec<OllamaModel>,
    pub model_count: u32,
    /// Host the state was read from (default `http://127.0.0.1:11434`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoadedModel {
    pub name: String,
    /// Bytes of VRAM.
    pub vram: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OllamaModel {
    pub name: String,
    pub size: u64,
    pub parameter_size: String,
    pub quantization: String,
}
