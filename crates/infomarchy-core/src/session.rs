//! `snapshot.ai.sessions[]` — one live agent session card.

use serde::{Deserialize, Serialize};

use crate::serde_util::null_default;
use crate::EpochMs;

/// Known agent providers (the `provider` string on a session / recent row).
pub const PROVIDERS: &[&str] = &[
    "claude", "codex", "grok", "grokbot", "opencode", "pi", "hermes", "kimi", "cursor",
    "antigravity", "agy", "gemini", "copilot", "ollama",
];

/// One live AI agent session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiSession {
    pub provider: String,
    pub pid: i32,
    /// Home-relative (`~/...`) working directory.
    pub cwd: String,
    pub project: String,
    /// `claude -p`, `codex exec`, ... — no terminal. [LOCAL headless-lanes]
    pub headless: bool,
    pub model: String,
    pub started_at: EpochMs,
    pub uptime_sec: f64,
    /// Primary session id (transcript id).
    pub session: String,
    #[serde(deserialize_with = "null_default")]
    pub session_ids: Vec<String>,
    /// Named agent (Claude agents / Grok Bot).
    pub name: String,
    pub job_id: String,
    /// Multiplexer hosts (tmux / herdr / boomux / background daemon).
    #[serde(deserialize_with = "null_default")]
    pub hosts: Vec<SessionHost>,
    /// Hyprland window that shows the session, if any.
    pub window: Option<WindowRef>,
    /// Redacted, truncated argv tail.
    pub args: String,
    pub resources: Option<SessionResources>,
    pub busy: bool,
    pub repo_root: String,
    pub git: Option<GitState>,
    pub changes: Option<RepoChanges>,
    pub ci: Option<CiState>,
    /// `""`, `"waiting"`, `"blocked"`, `"review"`, `"crashed"`...
    pub attention: String,
    pub attention_reason: String,
    /// `"answer"`, `"review"`, `"resume"`...
    pub attention_action: String,
    pub attention_detail: String,
    /// One-line topic synopsis (Ollama-refined when enabled).
    pub topic: String,
    pub topic_at: EpochMs,
    pub idle_since: EpochMs,
    pub stale: bool,
    /// Last transcript activity (headless lanes use it for busy).
    pub activity_at: EpochMs,
    /// Grok Bot roster entries attached to a grok session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bots: Option<Vec<crate::providers::GrokBotEntry>>,
    /// Background-daemon kind (`"claude"` for `claude bg-pty-host`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub background: String,
}

impl AiSession {
    /// Stable notification/event id (`sessionEventId` in notification-events.ts):
    /// `provider:session` when the session id looks stable, else
    /// `provider:pid:startedAt`.
    pub fn event_id(&self) -> String {
        let provider: String = self.provider.chars().take(32).collect::<String>().to_lowercase();
        let stable = &self.session;
        let ok = stable.len() >= 8
            && stable.len() <= 128
            && stable.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && stable.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !provider.is_empty() && ok {
            format!("{provider}:{stable}")
        } else {
            format!("{provider}:{}:{}", self.pid.max(0), self.started_at.max(0))
        }
    }

    pub fn needs_attention(&self) -> bool {
        !self.attention.is_empty()
    }
}

/// Where a session lives besides (or instead of) a Hyprland window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionHost {
    pub kind: HostKind,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attached: Option<bool>,
    /// Background sessions: the id `claude attach` takes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach_id: Option<String>,
    /// An attached client is currently showing this very pane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_pane: Option<bool>,
    /// tmux server socket.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// Herdr session socket (`HERDR_SOCKET_PATH`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socket: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostKind {
    Herdr,
    Boomux,
    #[default]
    Tmux,
    Background,
    #[serde(other)]
    Unknown,
}

/// A Hyprland client reference.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowRef {
    /// `0x...` client address.
    pub address: String,
    pub title: String,
    pub class: String,
    pub workspace: i32,
}

/// Resource attribution across the session's process tree.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionResources {
    pub cpu_pct: f64,
    pub rss: u64,
    pub processes: u32,
    pub gpu_memory: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitState {
    pub branch: String,
    pub upstream: String,
    pub ahead: u32,
    pub behind: u32,
    pub dirty: u32,
    pub staged: u32,
    pub untracked: u32,
    pub conflicts: u32,
    #[serde(deserialize_with = "null_default")]
    pub files: Vec<String>,
}

/// WHAT CHANGED card data for one repo.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RepoChanges {
    /// Stable hash of the change set; compared with `seenChanges` for "unseen".
    pub fingerprint: String,
    pub count: u32,
    pub staged: u32,
    pub untracked: u32,
    #[serde(deserialize_with = "null_default")]
    pub files: Vec<String>,
    pub test_files: u32,
    pub additions: u32,
    pub deletions: u32,
    pub head: String,
    pub head_short: String,
    pub commit_subject: String,
    pub committed_at: EpochMs,
}

/// GitHub Actions state for a repo head (`gh run list`), cached per repo.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CiState {
    /// `success`, `failure`, `pending`, `unavailable`, ...
    pub state: String,
    pub checked_at: EpochMs,
    pub stale: bool,
    pub name: String,
    pub head_sha: String,
    pub updated_at: String,
}

/// A headless agent lane (Nathan's local `headless-lanes` customization).
/// Derived from [`AiSession`] with `headless == true`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HeadlessLane {
    pub provider: String,
    pub pid: i32,
    pub cwd: String,
    pub project: String,
    pub model: String,
    pub session: String,
    pub started_at: EpochMs,
    pub activity_at: EpochMs,
    pub busy: bool,
    pub topic: String,
    pub cpu_pct: f64,
    pub rss: u64,
}

impl HeadlessLane {
    pub fn from_session(s: &AiSession) -> Self {
        let res = s.resources.clone().unwrap_or_default();
        Self {
            provider: s.provider.clone(),
            pid: s.pid,
            cwd: s.cwd.clone(),
            project: s.project.clone(),
            model: s.model.clone(),
            session: s.session.clone(),
            started_at: s.started_at,
            activity_at: s.activity_at,
            busy: s.busy,
            topic: s.topic.clone(),
            cpu_pct: res.cpu_pct,
            rss: res.rss,
        }
    }
}
