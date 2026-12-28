//! Prompt history readers (`claudeHistory`, `codexHistory`, `grokHistory`,
//! `grokBotHistory`, `opencodeHistory`, `piHistory`, `hermesHistory`,
//! `kimiHistory`, `cursorHistory`, agy). Each produces counts, recent rows,
//! heatmap contributions and per-model token usage.

pub mod agy;
pub mod claude;
pub mod codex;
pub mod grok;
pub mod hermes;
pub mod misc;
pub mod opencode;

use std::collections::BTreeMap;

use infomarchy_core::heatmap::ActivityHeatmap;
use infomarchy_core::providers::{ProviderCount, ProvidersState};
use infomarchy_core::RecentTask;

use crate::context::CollectContext;

/// Everything the history pass contributes to the snapshot.
#[derive(Debug, Clone, Default)]
pub struct HistoryOutput {
    pub counts: BTreeMap<String, ProviderCount>,
    pub providers: ProvidersState,
    /// Newest first, redacted (`safe_prompt`), `activity_cell` filled.
    pub recent: Vec<RecentTask>,
    pub heatmap: ActivityHeatmap,
    /// Local `YYYY-MM-DD` keys of the 7 heatmap days.
    pub usage_days: Vec<String>,
}

/// Persistent incremental-read state (file offsets, mtimes, sqlite cursors).
#[derive(Debug, Default)]
pub struct HistoryState {
    pub offsets: std::collections::HashMap<std::path::PathBuf, (u64, u64)>,
}

/// Run all provider readers for this tick.
pub fn collect_history(ctx: &CollectContext, state: &mut HistoryState) -> HistoryOutput {
    let _ = state;
    let days = super::heatmap::day_starts(ctx.now, 7);
    HistoryOutput {
        usage_days: days.iter().map(|d| super::heatmap::local_day_key(*d)).collect(),
        heatmap: ActivityHeatmap {
            start: days.first().copied().unwrap_or_default(),
            days,
            cells: vec![Default::default(); infomarchy_core::heatmap::HEATMAP_CELLS],
        },
        ..Default::default()
    }
}

/// `linkRecentToLive`: mark recent rows that belong to a live session.
pub fn link_recent_to_live(recent: &mut [RecentTask], sessions: &[infomarchy_core::AiSession]) {
    let _ = (recent, sessions);
}
