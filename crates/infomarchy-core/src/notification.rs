//! Desktop notification events (`notification-events.ts`).

use serde::{Deserialize, Serialize};

use crate::EpochMs;

/// A notification the UI/daemon may raise (deduped by `key` via
/// `DashboardSettings::notification_events`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationEvent {
    /// Dedup key, e.g. `attention:<id>:<attention>:<reason>:<episode>` or
    /// `ended:<provider>:<pid>:<startedAt>:<...>`.
    pub key: String,
    pub provider: String,
    pub title: String,
    pub body: String,
    pub urgency: Urgency,
    /// `provider:pid:attention:reason` — links to `attentionMuted`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attention_key: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Urgency {
    #[default]
    Low,
    Normal,
}

/// Session state carried between ticks to derive events (2-poll disappearance
/// rule via `misses`; `episode` bumps on each new attention episode).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TrackedSession {
    pub id: String,
    pub provider: String,
    pub pid: i32,
    pub started_at: EpochMs,
    pub session: String,
    pub project: String,
    pub topic: String,
    pub attention: String,
    pub attention_reason: String,
    pub misses: u32,
    pub episode: u32,
}
