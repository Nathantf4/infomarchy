//! CLI ⇄ daemon protocol over `$XDG_RUNTIME_DIR/infomarchy.sock`.
//!
//! Wire format: one JSON [`IpcCommand`] per line from the client, one JSON
//! [`IpcResponse`] line back, then the server closes the connection. Max
//! request size [`MAX_REQUEST_BYTES`]. Socket mode 0600.

use serde::{Deserialize, Serialize};

use crate::action::ActionRequest;

pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const SOCKET_NAME: &str = "infomarchy.sock";

/// Set/toggle/get operand for boolean verbs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "op", content = "value")]
pub enum Toggle {
    Toggle,
    Set(bool),
    Get,
}

impl Toggle {
    /// Apply to a current value; returns the new value.
    pub fn apply(self, current: bool) -> bool {
        match self {
            Toggle::Toggle => !current,
            Toggle::Set(v) => v,
            Toggle::Get => current,
        }
    }
}

/// UI_SPEC §6.3: booleans accept `1|true|on|yes`; anything else is false.
pub fn parse_bool(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum IpcCommand {
    /// Liveness probe.
    Ping,
    /// SUPER+D: overlay toggle/open/close (`Set(true)` = open).
    Overlay { op: Toggle },
    /// SUPER+I: cards on/off (wallpaper 0.32 ↔ 1.0). Persisted `dashboardVisible`.
    Dashboard { op: Toggle },
    /// Privacy mode (persisted).
    Privacy { op: Toggle },
    /// Collect now.
    Refresh,
    /// Demo data (runtime marker only, never persisted).
    Demo { op: Toggle },
    /// Re-read theme + wallpaper now.
    ThemeReload,
    /// Runtime wallpaper opacity 0..1 (not persisted).
    WallpaperOpacity { value: f32 },
    /// `background refresh` (re-read symlink).
    BackgroundRefresh,
    /// `background set <path>`.
    BackgroundSet { path: String },
    /// `background selector`.
    BackgroundSelector,
    /// Section chip on/off.
    Section { id: String, op: Toggle },
    Notifications { op: Toggle },
    QuietHours { op: Toggle },
    HideQuiet { op: Toggle },
    QuietMinutes { value: Option<u32> },
    OllamaHost { value: Option<String> },
    /// Full snapshot JSON (`infomarchy snapshot --json`).
    Snapshot,
    /// Nathan's `sessionsSnapshot`: `{ts, sessions, visibleSessions, swarms, quietMinutes, upstairs}`.
    SessionsSnapshot,
    /// Measured layout widths (debug).
    Geometry,
    /// Run an action in the daemon.
    Action { request: ActionRequest },
    /// Stop the daemon.
    Quit,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IpcResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl IpcResponse {
    pub fn ok() -> Self {
        Self { ok: true, ..Default::default() }
    }
    pub fn with_data(data: serde_json::Value) -> Self {
        Self { ok: true, data: Some(data), error: None }
    }
    pub fn err(e: impl Into<String>) -> Self {
        Self { ok: false, error: Some(e.into()), data: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_roundtrip() {
        let c = IpcCommand::Overlay { op: Toggle::Toggle };
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(s, r#"{"cmd":"overlay","op":{"op":"toggle"}}"#);
        assert_eq!(serde_json::from_str::<IpcCommand>(&s).unwrap(), c);
        let a = IpcCommand::Action { request: ActionRequest::FocusWindow { address: "0x1".into() } };
        let back: IpcCommand = serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
        assert_eq!(back, a);
        assert!(parse_bool("ON") && parse_bool("1") && !parse_bool("nah"));
        assert!(Toggle::Toggle.apply(false) && !Toggle::Set(false).apply(true));
    }
}
