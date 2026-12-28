//! `opencode` history reader. See `history/mod.rs` for the shared output shape.

use crate::context::CollectContext;

/// Read new history since the last tick and fold it into `out`.
pub fn read(ctx: &CollectContext, state: &mut super::HistoryState, out: &mut super::HistoryOutput) {
    let _ = (ctx, state, out);
}
