//! # infomarchy-collect
//!
//! Produces a [`infomarchy_core::Snapshot`] per tick — the Rust replacement for
//! `collector.ts` + `swarm-board.ts` + `github-activity.ts` + `gitea-activity.ts`
//! + `history-time.ts` + `ai-ops.ts` + `notification-events.ts`.
//!
//! ## Ownership (Wave 2) — see ARCHITECTURE.md
//! * `context.rs`, `util.rs`, `proc_table.rs` (type only), `lib.rs`: **frozen
//!   interfaces** (architect). Change only by posting on the board first.
//! * `sessions/**` + `ProcTable::scan` body: **Group A (collect-sessions)**.
//! * `data/**`, `engine.rs`: **Group B (collect-data)**.
//!
//! The pipeline mirrors `runCollector()`:
//! 1. `ProcTable::scan()` (one /proc pass shared by everyone)
//! 2. in parallel: machine stats, sessions, ollama, external ip, github, gitea
//! 3. swarm board, history readers (counts / recent / heatmap / usage)
//! 4. session post-processing: headless activity, topics, staleness, CI, repo health
//! 5. notifications + needs-you derivation, prev-state persistence

pub mod context;
pub mod data;
pub mod engine;
pub mod proc_table;
pub mod sessions;
pub mod util;

pub use context::{CollectContext, CollectEnv};
pub use engine::Engine;
pub use proc_table::{Proc, ProcTable};

/// Errors a collector may surface. Collectors are **never fatal** to the
/// snapshot: the engine logs the error and uses the section's default.
#[derive(Debug, thiserror::Error)]
pub enum CollectError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("command `{cmd}` failed: {reason}")]
    Command { cmd: String, reason: String },
    #[error("timed out after {0:?}")]
    Timeout(std::time::Duration),
    #[error("{0}")]
    Other(String),
}

pub type Result<T, E = CollectError> = std::result::Result<T, E>;
