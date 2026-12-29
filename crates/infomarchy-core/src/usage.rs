//! USAGE & LIMITS (`agentsUsage()` — via omarchy agents / provider files).

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::serde_util::null_default;
use crate::EpochMs;

/// Usage keyed by provider id, in display order (`agy`, `claude`, `codex`,
/// `copilot`, `cursor`, `deepseek`, ..., `local`, `opencode`). Order is kept.
pub type UsageLimits = IndexMap<String, ProviderUsage>;

/// One provider tab on the USAGE card.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderUsage {
    /// Display name ("Claude Code").
    pub name: String,
    pub ready: bool,
    /// Plan ("Max 20x", "Ultra", "Pro").
    pub tier_label: String,
    pub has_token_data: bool,
    /// Per-model token share (meters under the chart).
    #[serde(deserialize_with = "null_default")]
    pub models: Vec<ModelShare>,
    /// Rate-limit windows (SESSION / WEEKLY / ...), percent 0..1.
    #[serde(deserialize_with = "null_default")]
    pub limits: Vec<UsageLimit>,
    pub today_prompts: u64,
    pub today_sessions: u64,
    pub today_total_tokens: u64,
    pub total_prompts: u64,
    pub total_sessions: u64,
    pub updated_at: EpochMs,
    /// Lifetime token usage per model id.
    #[serde(deserialize_with = "null_default")]
    pub model_usage: IndexMap<String, TokenUsage>,
    /// 7-day trend source (oldest first).
    #[serde(deserialize_with = "null_default")]
    pub recent_days: Vec<RecentDay>,
    pub usage_status_text: String,
    /// Tokens per day for the 7 `usageDays` (oldest first) — 7-day trend chart.
    #[serde(deserialize_with = "null_default")]
    pub daily_tokens: Vec<u64>,
    /// Estimated $ value from `pricing.json`.
    #[serde(deserialize_with = "null_default")]
    pub value: UsageValue,
    /// Provider-specific scalar (e.g. `local.tokens`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelShare {
    pub id: String,
    pub today_tokens: u64,
    pub lifetime_tokens: u64,
    pub sessions: u64,
    /// 0..1 share of lifetime tokens.
    pub share: f64,
}

/// A rate-limit window with forecast.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageLimit {
    pub label: String,
    pub title: String,
    /// Used fraction 0..1.
    pub percent: f64,
    /// ISO-8601 reset time, `""` when unknown.
    pub resets_at: String,
    /// Projected fraction at reset (>1 means the limit will be hit).
    pub forecast: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
}

impl TokenUsage {
    pub fn total(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cache_read_input_tokens + self.cache_creation_input_tokens
    }
    pub fn add(&mut self, o: &TokenUsage) {
        self.input_tokens += o.input_tokens;
        self.output_tokens += o.output_tokens;
        self.cache_read_input_tokens += o.cache_read_input_tokens;
        self.cache_creation_input_tokens += o.cache_creation_input_tokens;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecentDay {
    /// `YYYY-MM-DD` local day.
    pub date: String,
    /// Daily token total. Normalized to `messageCount` across all providers
    /// (including OpenCode, where TS emitted `tokens`); deserialization accepts
    /// `messageCount`, `tokens`, and `totalTokens` so TS snapshots load losslessly.
    #[serde(alias = "tokens", alias = "totalTokens")]
    pub message_count: u64,
}

/// Estimated API-equivalent value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageValue {
    /// USD, `null` when nothing is priced.
    pub lifetime: Option<f64>,
    pub today: Option<f64>,
    /// Fraction of tokens with a known price.
    pub priced_share: f64,
    /// Model ids missing from `pricing.json`.
    #[serde(deserialize_with = "null_default")]
    pub unpriced: Vec<String>,
    #[serde(deserialize_with = "null_default")]
    pub totals: TokenUsage,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_day_accepts_message_count_and_tokens_aliases() {
        let a: RecentDay = serde_json::from_str(r#"{"date":"2026-12-28","messageCount":42}"#).unwrap();
        let b: RecentDay = serde_json::from_str(r#"{"date":"2026-12-28","tokens":983144}"#).unwrap();
        let c: RecentDay = serde_json::from_str(r#"{"date":"2026-12-28","totalTokens":77}"#).unwrap();
        assert_eq!(a.message_count, 42);
        assert_eq!(b.message_count, 983_144);
        assert_eq!(c.message_count, 77);
    }
}
