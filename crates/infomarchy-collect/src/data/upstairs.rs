//! UPSTAIRS MACHINE: read `upstairs.json` (external poller). Stale after 20 s.

use infomarchy_core::UpstairsState;

use crate::context::CollectContext;

pub const STALE_AFTER_SECS: i64 = 20;

pub fn read_upstairs(ctx: &CollectContext) -> Option<UpstairsState> {
    let text = crate::util::read_bounded(&ctx.state_dir.join("upstairs.json"), 256 * 1024)?;
    serde_json::from_str(&text).ok()
}
