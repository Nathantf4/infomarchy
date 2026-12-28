//! NEXT ACTIONS strip ("needs you" signals, `ai-ops.ts`). Derived from the
//! snapshot + settings by `infomarchy-collect::data::needs_you`; the UI only
//! renders them.

use serde::{Deserialize, Serialize};

use crate::EpochMs;

/// One actionable signal on the NEXT ACTIONS card.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NeedsYouSignal {
    /// Stable key, used for `attentionMuted` snooze/dismiss.
    pub key: String,
    pub kind: SignalKind,
    /// Sort weight: higher first.
    pub priority: i32,
    pub provider: String,
    pub pid: Option<i32>,
    pub project: String,
    pub repo: String,
    /// Short label ("needs your answer", "CI failing", "2 agents").
    pub title: String,
    pub detail: String,
    /// What a click does (`focus`, `answer`, `review`, `resume`, `open`).
    pub action: String,
    pub since: Option<EpochMs>,
    /// Window to focus, when known.
    pub address: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignalKind {
    /// Agent waiting for permission / an answer.
    #[default]
    Waiting,
    /// Agent blocked.
    Blocked,
    /// Agent finished — ready for review.
    Review,
    /// Agent crashed.
    Crashed,
    /// Several agents share one repo.
    SharedRepo,
    /// CI failing on a repo head.
    CiFailing,
    /// Merge conflicts.
    Conflict,
    /// Swarm monitor reported a stall.
    SwarmStalled,
    /// Usage limit about to be hit (forecast > 1).
    LimitForecast,
}

/// Status chips shown at the top of NEXT ACTIONS (`ALERTS OFF`,
/// `QUIET 22-08 OFF`, provider toggles).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NeedsYouSummary {
    pub signals: Vec<NeedsYouSignal>,
    pub shared_repos: u32,
    pub alerts_enabled: bool,
    pub quiet_hours: Option<(u8, u8)>,
}
