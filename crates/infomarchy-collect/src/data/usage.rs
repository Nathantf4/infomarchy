//! USAGE & LIMITS (`agentsUsage()`): provider plans/limits (omarchy agents
//! data, provider auth/limit files), per-model token usage, 7-day trend,
//! forecast at reset, value via `pricing`.

use infomarchy_core::UsageLimits;

use crate::context::CollectContext;

/// Build usage for every known provider (display order preserved).
pub async fn collect_usage(ctx: &CollectContext, history: &super::history::HistoryOutput) -> UsageLimits {
    let _ = (ctx, history);
    UsageLimits::default()
}

/// Linear forecast of a limit's used fraction at reset time.
pub fn forecast(percent: f64, window_start_ms: i64, resets_at_ms: i64, now: i64) -> Option<f64> {
    let elapsed = (now - window_start_ms) as f64;
    let total = (resets_at_ms - window_start_ms) as f64;
    (elapsed > 0.0 && total > 0.0 && now < resets_at_ms).then(|| percent * total / elapsed)
}
