//! The top-level snapshot. Shape is identical to the object `runCollector()`
//! builds in `collector.ts` (see `snapshot = { ts, hyprLua, host, user,
//! machine, ai }`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::heatmap::{ActivityHeatmap, ForgeHeatmap};
use crate::machine::MachineStats;
use crate::notification::NotificationEvent;
use crate::providers::{ProviderCount, ProvidersState};
use crate::recent::RecentTask;
use crate::repo::{RepoCollision, RepoHealth, WorkspaceGroup};
use crate::serde_util::null_default;
use crate::session::{AiSession, HeadlessLane};
use crate::swarm::SwarmBoardState;
use crate::upstairs::UpstairsState;
use crate::usage::UsageLimits;
use crate::EpochMs;

/// Current wire/schema version of [`Snapshot`]. Bump on breaking changes.
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// Hard caps inherited from the TypeScript collector (`frameSnapshot`/`sanitizeForUi`).
pub mod limits {
    /// Max characters of any string in a UI frame.
    pub const MAX_UI_STRING_CHARS: usize = 512;
    /// Max items of any array in a UI frame.
    pub const MAX_UI_ARRAY_ITEMS: usize = 1024;
    /// Max recent-prompt rows kept for heatmap drill-down.
    pub const MAX_RECENT_ROWS: usize = 1000;
    /// Recent rows always kept for the default view.
    pub const MIN_RECENT_ROWS: usize = 40;
    /// Max nesting depth of the sanitized snapshot.
    pub const MAX_JSON_DEPTH: usize = 12;
}

/// One complete desk snapshot.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Snapshot {
    /// Collection time (epoch ms).
    pub ts: EpochMs,
    /// Hyprland >= 0.56 takes Lua in `hyprctl dispatch`.
    pub hypr_lua: bool,
    pub host: Option<String>,
    pub user: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub machine: MachineStats,
    #[serde(deserialize_with = "null_default")]
    pub ai: AiState,
    /// Upstairs (remote compute) telemetry read from `upstairs.json`. Not part
    /// of the TS frame (QML read the file directly); carried here so the UI
    /// has one source of truth. Skipped when absent for TS-frame parity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstairs: Option<UpstairsState>,
    /// True when produced by demo mode (`--demo`).
    #[serde(skip_serializing_if = "crate::serde_util::is_false")]
    pub demo: bool,
}

/// Everything under `snapshot.ai`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiState {
    /// Live agent sessions, newest `startedAt` first.
    #[serde(deserialize_with = "null_default")]
    pub sessions: Vec<AiSession>,
    /// Per-repo health rows (PROJECT HEALTH card).
    #[serde(deserialize_with = "null_default")]
    pub projects: Vec<RepoHealth>,
    /// Sessions grouped by Hyprland workspace.
    #[serde(deserialize_with = "null_default")]
    pub workspaces: Vec<WorkspaceGroup>,
    /// Subset of `sessions` with a non-empty `attention`.
    #[serde(deserialize_with = "null_default")]
    pub attention: Vec<AiSession>,
    /// Desktop-notification events derived this tick.
    #[serde(deserialize_with = "null_default")]
    pub events: Vec<NotificationEvent>,
    /// Repos with more than one live agent ("SHARED" chips).
    #[serde(deserialize_with = "null_default")]
    pub collisions: Vec<RepoCollision>,
    /// Prompt counts per provider (today / week / total).
    #[serde(deserialize_with = "null_default")]
    pub counts: BTreeMap<String, ProviderCount>,
    /// Per-provider history detail (Codex threads, Grok Bot roster, Ollama...).
    #[serde(deserialize_with = "null_default")]
    pub providers: ProvidersState,
    /// USAGE & LIMITS, keyed by provider id (`claude`, `codex`, `agy`, ...).
    #[serde(deserialize_with = "null_default")]
    pub usage: UsageLimits,
    /// Local day keys (`YYYY-MM-DD`) for the 7 usage/heatmap days, oldest first.
    #[serde(deserialize_with = "null_default")]
    pub usage_days: Vec<String>,
    /// ACTIVITY · LAST 7 DAYS (prompts per hour per provider).
    #[serde(deserialize_with = "null_default")]
    pub heatmap: ActivityHeatmap,
    #[serde(deserialize_with = "null_default")]
    pub github: ForgeHeatmap,
    #[serde(deserialize_with = "null_default")]
    pub gitea: ForgeHeatmap,
    /// Recent prompts (RECENT card + heatmap drill-down).
    #[serde(deserialize_with = "null_default")]
    pub recent: Vec<RecentTask>,
    pub recent_truncated: bool,
    /// SWARM BOARD (Nathan's local customization).
    #[serde(deserialize_with = "null_default")]
    pub swarms: SwarmBoardState,
}

impl AiState {
    /// Headless lanes (`claude -p`, `codex exec`, ...) — Nathan's local
    /// customization. Derived view over `sessions` where `headless == true`.
    pub fn headless_lanes(&self) -> Vec<HeadlessLane> {
        self.sessions
            .iter()
            .filter(|s| s.headless)
            .map(HeadlessLane::from_session)
            .collect()
    }
}

impl Snapshot {
    /// Parse a plain JSON snapshot (e.g. `infomarchy snapshot --json`).
    /// Lenient: `null` object fields fall back to their defaults (the TS
    /// collector emits `null` for "unknown" numbers like a first-tick CPU%).
    /// Always parse foreign snapshots through this (or [`Self::from_value`]),
    /// not `serde_json::from_str::<Snapshot>` directly.
    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        Self::from_value(serde_json::from_str(text)?)
    }

    /// Lenient typed conversion of an already-parsed JSON value.
    pub fn from_value(mut v: serde_json::Value) -> Result<Self, serde_json::Error> {
        strip_null_fields(&mut v);
        serde_json::from_value(v)
    }

    /// Parse the TypeScript collector's chunked stdout frames
    /// (`{"v":1,"type":"chunk","data":"..."}` lines then `{"type":"end"}`).
    /// Returns `None` on an error frame or malformed input.
    pub fn from_ts_frames(text: &str) -> Option<Self> {
        let mut payload = String::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let frame: serde_json::Value = serde_json::from_str(line).ok()?;
            match frame.get("type").and_then(|t| t.as_str()) {
                Some("chunk") => payload.push_str(frame.get("data")?.as_str()?),
                Some("end") => break,
                _ => return None,
            }
        }
        Self::from_json(&payload).ok()
    }

    /// Serialize to compact JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }
}

/// Remove `null`-valued object fields recursively (array elements are kept so
/// positional data like heatmap cells keeps its indices). With
/// `#[serde(default)]` everywhere, a removed field becomes its default
/// (`None` for `Option`s), which is exactly the TS `|| default` reading.
pub fn strip_null_fields(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(m) => {
            m.retain(|_, x| !x.is_null());
            m.values_mut().for_each(strip_null_fields);
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(strip_null_fields),
        _ => {}
    }
}
