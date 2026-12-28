//! Git state per repo (branch/upstream/ahead/behind/dirty/staged/untracked/
//! conflicts/files), WHAT CHANGED fingerprints (`repostate-cache.json`),
//! CI via `gh run list` (`prev.ciByRepo`), `projectHealth`,
//! `workspaceGroups`, `repoCollisions`.

use infomarchy_core::repo::{RepoCollision, WorkspaceGroup};
use infomarchy_core::{AiSession, RepoHealth};

use crate::context::CollectContext;

/// Attach `repo_root`, `git`, `changes`, `ci` to each session (cached).
pub async fn attach_repo_state(ctx: &CollectContext, sessions: &mut [AiSession]) {
    let _ = (ctx, sessions);
}

pub fn project_health(sessions: &[AiSession]) -> Vec<RepoHealth> {
    let _ = sessions;
    Vec::new()
}

pub fn workspace_groups(sessions: &[AiSession]) -> Vec<WorkspaceGroup> {
    let _ = sessions;
    Vec::new()
}

pub fn repo_collisions(sessions: &[AiSession]) -> Vec<RepoCollision> {
    let _ = sessions;
    Vec::new()
}
