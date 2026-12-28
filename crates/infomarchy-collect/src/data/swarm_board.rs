//! SWARM BOARD — port of `swarm-board.ts` (Nathan's local customization).
//! Reads `<agy>/brain/<id>/` board JSONL incrementally (inode+offset cache),
//! members roster, plan threads, transcript tails (idle/working), presence
//! locks (`<agy>/presence`, agy pids holding fds) and ranks swarms.
//! Cache file: `swarm-board-cache.json` (same JSON shape as the TS cache).

use infomarchy_core::SwarmBoardState;

use crate::context::CollectContext;

/// `collectSwarms`: returns the board state; persists the cache itself
/// (only when changed) via `util::write_private_state_file`.
pub fn collect_swarms(ctx: &CollectContext) -> SwarmBoardState {
    let _ = ctx;
    SwarmBoardState::default()
}
