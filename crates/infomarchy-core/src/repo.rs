//! PROJECT HEALTH rows, workspace groups and repo collisions.

use serde::{Deserialize, Serialize};

use crate::serde_util::null_default;
use crate::session::{CiState, GitState, RepoChanges, WindowRef};
use crate::EpochMs;

/// One repository row on the PROJECT HEALTH card (`projectHealth()`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RepoHealth {
    /// Grouping key (repo root, home-relative).
    pub key: String,
    pub project: String,
    pub cwd: String,
    pub repo_root: String,
    pub provider: String,
    pub git: Option<GitState>,
    pub changes: Option<RepoChanges>,
    pub ci: Option<CiState>,
    /// `changed`, `clean`, `no-repo`, `conflict`, `failing`, ...
    pub status: String,
    #[serde(deserialize_with = "null_default")]
    pub agents: Vec<AgentRef>,
}

/// Minimal reference to a live agent (click target).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentRef {
    pub provider: String,
    pub pid: i32,
    pub window: Option<WindowRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<EpochMs>,
}

/// Sessions on one Hyprland workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceGroup {
    pub workspace: i32,
    #[serde(deserialize_with = "null_default")]
    pub agents: Vec<AgentRef>,
}

/// More than one live agent in the same repo.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RepoCollision {
    pub repo: String,
    pub project: String,
    #[serde(deserialize_with = "null_default")]
    pub agents: Vec<AgentRef>,
}
