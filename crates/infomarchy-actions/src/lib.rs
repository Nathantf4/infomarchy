//! # infomarchy-actions
//!
//! Every side effect lives here so the UI and collectors stay pure.
//! Owned in Wave 2 by the **actions** worker (all files under `src/`), except
//! `ipc/` and `settings_store.rs`, which are implemented by the architect and
//! frozen (extend only after posting on the board).
//!
//! Ports: `ai-ops.ts` (dispatch side), `ollama-control.ts`, `window-preview.ts`,
//! `herdr-focus.ts` (with Nathan's uncommitted `[\x00-\x1f\x7f\s]` fix),
//! `resume-session.ts`, `stop-session.ts`, `session-actions.ts`,
//! `copy-text.ts`, notification delivery, `Infomarchy.qml` background/theme IPC.

pub mod clipboard;
pub mod hyprland;
pub mod ipc;
pub mod multiplexer;
pub mod notify;
pub mod ollama;
pub mod pidcheck;
pub mod preview;
pub mod session_control;
pub mod settings_store;
pub mod theme_watch;
pub mod wallpaper;

use infomarchy_core::{ActionRequest, ActionResult};

/// Execute one action. Never panics; failures come back as `ok: false`.
pub async fn execute(req: ActionRequest) -> ActionResult {
    use ActionRequest::*;
    match req {
        FocusWindow { address } => hyprland::focus_window(&address).await,
        FocusSession { provider, pid, started_at } => multiplexer::focus_session(&provider, pid, started_at).await,
        ResumeSession { provider, session, cwd } => session_control::resume(&provider, &session, &cwd).await,
        StopSession { provider, pid, started_at } => session_control::stop(&provider, pid, started_at).await,
        EndSession { provider, pid, started_at } => session_control::end(&provider, pid, started_at).await,
        AttachSession { attach_id } => session_control::attach(&attach_id).await,
        CopyText { text } => clipboard::copy_text(&text).await,
        CaptureWindowPreview { address } => preview::capture(&address).await,
        OllamaLoad { model, host } => ollama::load(&model, host.as_deref()).await,
        OllamaUnload { model, host } => ollama::unload(&model, host.as_deref()).await,
        OpenPath { path } => session_control::open_path(&path).await,
        OpenUrl { url } => session_control::open_url(&url).await,
        Notify { title, body, urgency } => notify::send(&title, &body, urgency).await,
        WallpaperSelector => wallpaper::run_selector().await,
        FocusSwarm { swarm_id, pid } => multiplexer::focus_swarm(&swarm_id, pid).await,
    }
}

pub(crate) fn todo_result(what: &str) -> ActionResult {
    ActionResult::err(format!("{what}: not implemented yet"))
}
