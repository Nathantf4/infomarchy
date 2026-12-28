//! GITHUB · LAST 7 DAYS (`github-activity.ts`): `gh api` events + commits
//! walk/backfill/reconcile, store `github-activity.json` (0600), backoff
//! `min(5m, 1m·2^min(fail,8))`, `INFOMARCHY_SKIP_GITHUB`.

use infomarchy_core::ForgeHeatmap;

use crate::context::CollectContext;

pub async fn collect_github(ctx: &CollectContext, days: &[i64]) -> ForgeHeatmap {
    let _ = ctx;
    ForgeHeatmap { state: "loading".into(), days: days.to_vec(), coverage: "partial".into(), ..Default::default() }
}
