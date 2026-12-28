//! User-initiated actions (clicks, keys, IPC) executed by `infomarchy-actions`.

use serde::{Deserialize, Serialize};

use crate::EpochMs;

/// Every side-effecting action the UI or CLI can request. Executed by
/// `infomarchy_actions::execute`. All pid-targeted actions re-verify the pid
/// (`/proc/<pid>/stat` start time + provider argv) before acting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum ActionRequest {
    /// Focus a Hyprland client by address (`hyprctl dispatch focuswindow`).
    FocusWindow { address: String },
    /// Focus the terminal/pane hosting a session (window → tmux/herdr/boomux).
    FocusSession { provider: String, pid: i32, started_at: EpochMs },
    /// Resume an ended session in a new terminal (`resume-session.ts`).
    ResumeSession { provider: String, session: String, cwd: String },
    /// SIGTERM a live session after confirmation (`stop-session.ts`).
    StopSession { provider: String, pid: i32, started_at: EpochMs },
    /// End (close) a session's terminal/pane.
    EndSession { provider: String, pid: i32, started_at: EpochMs },
    /// Attach to a background-daemon session (`claude attach <id>`).
    AttachSession { attach_id: String },
    /// Copy text to the Wayland clipboard (`wl-copy`, bounded).
    CopyText { text: String },
    /// Capture + blur a window preview (hover). Returns the PNG path.
    CaptureWindowPreview { address: String },
    /// Load an Ollama model (`/api/generate` keep_alive).
    OllamaLoad { model: String, host: Option<String> },
    /// Unload an Ollama model (keep_alive 0).
    OllamaUnload { model: String, host: Option<String> },
    /// Open a repo / path in the file manager or terminal.
    OpenPath { path: String },
    /// Open a URL (`xdg-open`), http(s) only.
    OpenUrl { url: String },
    /// Raise a desktop notification.
    Notify { title: String, body: String, urgency: crate::notification::Urgency },
    /// Run `omarchy-theme-bg-switcher` then `omarchy-theme-bg-set <path>`.
    WallpaperSelector,
    /// Focus a swarm coordinator (agy pid holding the presence lock).
    FocusSwarm { swarm_id: String, pid: Option<i32> },
    /// Move a Hyprland client silently to workspace 1..=10 (`movetoworkspacesilent`).
    MoveWindowToWorkspace { address: String, workspace: u32 },
    /// Control the active MPRIS media player (Media card).
    MediaControl { op: MediaOp },
}

/// Media playback control verb (MPRIS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaOp {
    PlayPause,
    Next,
    Previous,
}

/// Outcome of an action, reported back to the UI as a toast/status.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ActionResult {
    pub ok: bool,
    pub message: String,
    /// Navigation actions close the overlay on success (`navigated`).
    pub navigated: bool,
    /// Optional payload (e.g. preview PNG path).
    pub data: Option<serde_json::Value>,
}

impl ActionResult {
    pub fn ok(message: impl Into<String>) -> Self {
        Self { ok: true, message: message.into(), ..Default::default() }
    }
    pub fn err(message: impl Into<String>) -> Self {
        Self { ok: false, message: message.into(), ..Default::default() }
    }
    pub fn navigated(mut self) -> Self {
        self.navigated = true;
        self
    }
}
