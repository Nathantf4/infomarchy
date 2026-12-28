//! # infomarchy-core
//!
//! The one schema every other crate speaks:
//!
//! * [`snapshot::Snapshot`] — the full desk state the collector produces each
//!   tick. Field names serialize **exactly** like the original `collector.ts`
//!   frame (`camelCase`, same nesting), so `infomarchy snapshot --json` is a
//!   drop-in replacement for `bun collector.ts` and fixtures captured from the
//!   TypeScript collector deserialize unchanged.
//! * [`settings::DashboardSettings`] — `~/.local/state/infomarchy/dashboard.json`
//!   (version 4), loaded verbatim with the same normalization rules as
//!   `InfoSettings.qml`.
//! * [`theme::OmarchyTheme`] — the live Omarchy palette (`colors.toml`).
//! * [`ipc`] / [`action`] — the Unix-socket protocol between the CLI and the
//!   running daemon, and every user-initiated action.
//! * [`redact`] — credential redaction (verbatim port of `redactCredentials`).
//!
//! Every struct is `#[serde(default)]`: a missing or `null` field never fails a
//! whole snapshot, mirroring the defensive `|| {}` style of the QML.

pub mod action;
pub mod heatmap;
pub mod ipc;
pub mod machine;
pub mod needs_you;
pub mod notification;
pub mod paths;
pub mod providers;
pub mod recent;
pub mod redact;
pub mod repo;
pub mod serde_util;
pub mod session;
pub mod settings;
pub mod snapshot;
pub mod swarm;
pub mod theme;
pub mod upstairs;
pub mod usage;

pub use action::{ActionRequest, ActionResult, MediaOp};
pub use heatmap::{ActivityHeatmap, ForgeHeatmap, GitHubHeatmap, GiteaHeatmap};
pub use ipc::{IpcCommand, IpcResponse};
pub use machine::MachineStats;
pub use needs_you::NeedsYouSignal;
pub use notification::{NotificationEvent, TrackedSession};
pub use providers::{LocalAiState, ProvidersState};
pub use recent::RecentTask;
pub use repo::RepoHealth;
pub use session::{AiSession, HeadlessLane, SessionHost};
pub use settings::DashboardSettings;
pub use snapshot::{AiState, Snapshot};
pub use swarm::SwarmBoardState;
pub use theme::OmarchyTheme;
pub use upstairs::UpstairsState;
pub use usage::{ProviderUsage, UsageLimits};

/// Milliseconds since the Unix epoch — the unit of every `ts`/`*At` field in
/// the snapshot (JavaScript `Date.now()`).
pub type EpochMs = i64;

/// Current wall-clock time in epoch milliseconds.
pub fn now_ms() -> EpochMs {
    chrono::Utc::now().timestamp_millis()
}
