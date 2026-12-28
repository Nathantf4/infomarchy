//! # Group B — desk data (`collect-data` worker owns `data/**` and `engine.rs`).
//!
//! Suggested split if Group B is sharded:
//! * **B1:** `swarm_board`, `headless_lanes`, `history/**`, `heatmap`, `usage`, `pricing`
//! * **B2:** `github`, `gitea`, `repo_health`, `local_ai`, `machine`, `upstairs`,
//!   `needs_you`, `notifications`, `scheduler`, `demo`, `engine.rs`

pub mod demo;
pub mod gitea;
pub mod github;
pub mod headless_lanes;
pub mod heatmap;
pub mod history;
pub mod local_ai;
pub mod machine;
pub mod needs_you;
pub mod notifications;
pub mod pricing;
pub mod repo_health;
pub mod scheduler;
pub mod swarm_board;
pub mod upstairs;
pub mod usage;
