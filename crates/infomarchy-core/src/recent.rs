//! RECENT card rows (`snapshot.ai.recent[]`).

use serde::{Deserialize, Serialize};

use crate::session::WindowRef;
use crate::EpochMs;

/// One recent prompt across all providers (redacted, ≤140 chars).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecentTask {
    pub provider: String,
    pub ts: EpochMs,
    pub project: String,
    /// Redacted prompt text (`safePrompt`).
    pub text: String,
    pub session: String,
    /// Heatmap cell this prompt falls in (0..168), `-1` outside the week.
    pub activity_cell: i32,
    /// Linked to a live session.
    pub live: bool,
    pub window: Option<WindowRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<i32>,
}

impl RecentTask {
    /// `pinnedPrompts` key: `provider:session:ts`.
    pub fn pin_key(&self) -> String {
        format!("{}:{}:{}", self.provider, self.session, self.ts)
    }
}
