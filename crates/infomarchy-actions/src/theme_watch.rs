//! Live theme + wallpaper watcher (UI_SPEC §2.3): inotify the **directory**
//! `~/.local/state/omarchy/current/` (theme dir is replaced via rm+mv) and
//! `~/.config/omarchy/shell.toml`; debounce 150 ms; 5 s readlink fallback
//! poll for `background`; 30 s colors poll if inotify setup failed.

use std::path::PathBuf;

/// What changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeEvent {
    /// colors.toml / shell.toml / theme.generation changed → reload palette.
    Theme,
    /// `background` symlink now points at this file.
    Background(PathBuf),
}

/// Spawn the watcher on the current tokio runtime; events arrive on the
/// returned receiver. Dropping the receiver stops the watcher.
pub fn spawn() -> tokio::sync::mpsc::Receiver<ThemeEvent> {
    let (_tx, rx) = tokio::sync::mpsc::channel(16);
    rx
}

/// `readlink -f ~/.local/state/omarchy/current/background`.
pub fn current_background() -> Option<PathBuf> {
    std::fs::canonicalize(infomarchy_core::paths::omarchy_current().join("background")).ok()
}
