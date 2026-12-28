//! GITEA · LAST 7 DAYS (`gitea-activity.ts`): tea config resolution
//! (`$XDG_CONFIG_HOME/tea/config.yml`, `GITEA_HOST`, `GITEA_TOKEN`,
//! `INFOMARCHY_GITEA_LOGIN`), direct HTTP API via reqwest, sha256 cache key,
//! backoff `min(5, 2^(fail-1))` min. Empty state: "Gitea not configured · run tea login add".

use infomarchy_core::ForgeHeatmap;

use crate::context::CollectContext;

pub async fn collect_gitea(ctx: &CollectContext, days: &[i64]) -> ForgeHeatmap {
    let _ = ctx;
    ForgeHeatmap {
        state: "missing".into(),
        error: "run tea login add".into(),
        days: days.to_vec(),
        coverage: "partial".into(),
        ..Default::default()
    }
}
