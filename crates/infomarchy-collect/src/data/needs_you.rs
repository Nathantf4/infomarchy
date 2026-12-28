//! NEXT ACTIONS derivation (`ai-ops.ts`): attention sessions, shared repos,
//! CI failing, conflicts, swarm stalls, limit forecasts; filtered by
//! `attentionMuted` snoozes/dismissals.

use infomarchy_core::{DashboardSettings, NeedsYouSignal, Snapshot};

pub fn derive_signals(snapshot: &Snapshot, settings: &DashboardSettings) -> Vec<NeedsYouSignal> {
    let _ = (snapshot, settings);
    Vec::new()
}
