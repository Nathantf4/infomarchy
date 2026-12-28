//! # infomarchy-ui
//!
//! The desk (Layer::Background, one surface per output, no keyboard) and the
//! overlay (Layer::Overlay, created per toggle, exclusive keyboard on the
//! focused output) on `iced_layershell::build_pattern::daemon`.
//!
//! ## Ownership (Wave 2) — see ARCHITECTURE.md
//! * `common.rs`: **frozen interface** (architect) — ViewCtx / Effect /
//!   SettingsChange shared by cards and charts.
//! * `shell/**`, `widgets/**`: **ui-shell** worker.
//! * `cards/**`: **ui-cards** worker.
//! * `charts/**`: **ui-charts** worker.
//!
//! Cards and charts never import `shell`; they render from a [`common::ViewCtx`]
//! and return [`common::Effect`]s that the shell applies (actions, settings
//! writes, overlay close). This keeps the three UI workers on disjoint files.

pub mod cards;
pub mod charts;
pub mod common;
pub mod shell;
pub mod widgets;

pub use shell::{run, DaemonHandles, UiOptions};
