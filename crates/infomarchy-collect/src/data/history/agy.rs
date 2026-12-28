//! `agy` (Antigravity CLI) history reader.
//!
//! In `collector.ts`, `antigravity`/`agy` is live-only from `/proc` +
//! `swarm-board.ts` + `omarchy/agents/usage/agy.json` (no separate prompt
//! history file is ingested into `ai.recent` or `ai.providers`). Kept as a
//! dedicated module slot for parity with the workspace layout.

use crate::context::CollectContext;

/// No-op: agy data flows through `swarm_board`, `sessions`, and `usage`.
pub fn read(ctx: &CollectContext, state: &mut super::HistoryState, out: &mut super::HistoryOutput) {
    let _ = (ctx, state, out);
}
