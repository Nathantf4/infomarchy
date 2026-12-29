//! Live theme + wallpaper watcher (`UI_SPEC.md` §2.3):
//! - inotify `~/.local/state/omarchy/current/` (catches `rm -rf theme && mv
//!   next theme`, `theme.generation`, and `background` symlink swaps),
//!   `~/.local/state/omarchy/current/theme/` (catches in-place `colors.toml` /
//!   `shell.toml` edits, automatically re-attached after a `theme/` dir swap),
//!   and the parent directory of `~/.config/omarchy/shell.toml`
//! - 150 ms debounce before emitting [`ThemeEvent`]
//! - 5 s fallback poll for `current/background` (`readlink`) and `shell.toml` /
//!   theme file mtime+size changes (covers failed inotify setup or late-created
//!   config dirs)
//! - 30 s content fallback poll when any inotify watch is unavailable
//! - gracefully skips video wallpaper paths without crashing.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use infomarchy_core::OmarchyTheme;
use notify::{Event, RecursiveMode, Watcher};
use tokio::sync::mpsc;

/// Debounce interval for bursty theme/symlink swap events (`UI_SPEC.md` §2.3).
pub const DEBOUNCE_DURATION: Duration = Duration::from_millis(150);
/// Fallback `readlink` + `shell.toml` mtime poll interval (`Infomarchy.qml`).
pub const BG_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Fallback colors content poll interval if any inotify watch failed (`UI_SPEC.md` §2.3).
pub const COLORS_FALLBACK_POLL: Duration = Duration::from_secs(30);

/// What changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeEvent {
    /// `colors.toml` / `shell.toml` / `theme.generation` changed → reload palette.
    Theme,
    /// `background` symlink now points at this static image file.
    Background(PathBuf),
}

/// Resolve `current_dir/background` via canonicalize (`readlink -f`).
/// Returns `None` if missing, unreadable, or pointing at a video file.
pub fn current_background_in(current_dir: &Path) -> Option<PathBuf> {
    let resolved = std::fs::canonicalize(current_dir.join("background")).ok()?;
    if crate::wallpaper::is_video_path(&resolved) {
        tracing::debug!("ignoring video background symlink target: {}", resolved.display());
        return None;
    }
    Some(resolved)
}

/// `readlink -f ~/.local/state/omarchy/current/background` (static images only).
pub fn current_background() -> Option<PathBuf> {
    current_background_in(&infomarchy_core::paths::omarchy_current())
}

/// Load [`OmarchyTheme`] from `current_dir` + optional `user_shell_toml`,
/// applying live `decoration:rounding` (`max(rounding, 0)`).
pub fn load_theme_with_rounding(
    current_dir: &Path,
    user_shell_toml: Option<&Path>,
    rounding: Option<i64>,
) -> std::io::Result<OmarchyTheme> {
    let mut theme = OmarchyTheme::load(current_dir, user_shell_toml)?;
    if let Some(r) = rounding {
        theme.radius = r.max(0) as f32;
    }
    Ok(theme)
}

/// Load the live Omarchy theme from `$HOME/.local/state/omarchy/current/` +
/// `$HOME/.config/omarchy/shell.toml` + live `hyprctl getoption decoration:rounding`.
pub async fn load_live_theme() -> std::io::Result<OmarchyTheme> {
    let rounding = crate::hyprland::rounding().await;
    load_theme_with_rounding(
        &infomarchy_core::paths::omarchy_current(),
        Some(&infomarchy_core::paths::omarchy_user_shell_toml()),
        rounding,
    )
}

#[derive(Debug, Clone, Copy, Default)]
struct DirtyFlags {
    theme: bool,
    theme_dir_swapped: bool,
    background: bool,
}

fn classify_notify_event(
    event: &Event,
    current_dir: &Path,
    user_shell_toml: &Path,
) -> DirtyFlags {
    let mut flags = DirtyFlags::default();
    if matches!(event.kind, notify::EventKind::Access(_)) {
        return flags;
    }
    let user_shell_name = user_shell_toml.file_name();
    let user_shell_parent = user_shell_toml.parent();
    let theme_dir = current_dir.join("theme");

    for path in &event.paths {
        let name = path.file_name().and_then(OsStr::to_str);
        if path == user_shell_toml
            || (user_shell_parent.is_some_and(|p| path.parent() == Some(p))
                && path.file_name() == user_shell_name)
        {
            flags.theme = true;
            continue;
        }
        if path == &theme_dir {
            flags.theme = true;
            flags.theme_dir_swapped = true;
            continue;
        }
        if path.starts_with(current_dir) {
            match name {
                Some("background") => flags.background = true,
                Some("theme.generation" | "theme.name" | "colors.toml" | "shell.toml") => {
                    flags.theme = true;
                }
                _ => {}
            }
        }
    }
    flags
}

type FileStatSig = Option<(Option<SystemTime>, u64)>;

fn file_stat_sig(path: &Path) -> FileStatSig {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

fn theme_stat_signature(
    current_dir: &Path,
    user_shell_toml: &Path,
) -> [FileStatSig; 4] {
    [
        file_stat_sig(&current_dir.join("theme.generation")),
        file_stat_sig(&current_dir.join("theme/colors.toml")),
        file_stat_sig(&current_dir.join("theme/shell.toml")),
        file_stat_sig(user_shell_toml),
    ]
}

fn theme_fingerprint(
    current_dir: &Path,
    user_shell_toml: &Path,
) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    let gen_str = std::fs::read_to_string(current_dir.join("theme.generation")).ok();
    let colors = std::fs::read_to_string(current_dir.join("theme/colors.toml")).ok();
    let theme_shell = std::fs::read_to_string(current_dir.join("theme/shell.toml")).ok();
    let user_shell = std::fs::read_to_string(user_shell_toml).ok();
    (gen_str, colors, theme_shell, user_shell)
}

fn try_watch_non_recursive(watcher: &mut notify::RecommendedWatcher, dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    match watcher.watch(dir, RecursiveMode::NonRecursive) {
        Ok(()) => true,
        Err(e) => {
            tracing::debug!("theme_watch: watch {} failed: {e}", dir.display());
            false
        }
    }
}

/// Spawn the live theme + wallpaper watcher on the current tokio runtime;
/// events arrive on the returned receiver. Dropping the receiver stops the
/// watcher cleanly.
pub fn spawn() -> mpsc::Receiver<ThemeEvent> {
    spawn_with_config(
        infomarchy_core::paths::omarchy_current(),
        infomarchy_core::paths::omarchy_user_shell_toml(),
        DEBOUNCE_DURATION,
        BG_POLL_INTERVAL,
        COLORS_FALLBACK_POLL,
    )
}

/// Configurable/testable watcher entrypoint.
pub fn spawn_with_config(
    current_dir: PathBuf,
    user_shell_toml: PathBuf,
    debounce: Duration,
    bg_poll: Duration,
    colors_fallback_poll: Duration,
) -> mpsc::Receiver<ThemeEvent> {
    let (tx, rx) = mpsc::channel(16);

    tokio::spawn(async move {
        let (fs_tx, mut fs_rx) = mpsc::channel::<DirtyFlags>(64);

        let watch_current = current_dir.clone();
        let watch_shell = user_shell_toml.clone();
        let theme_dir = current_dir.join("theme");
        let shell_parent = user_shell_toml.parent().map(Path::to_path_buf);

        let mut current_watch_ok = false;
        let mut theme_watch_ok = false;
        let mut shell_watch_ok = false;

        let mut watcher = match notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(ev) = res {
                let flags = classify_notify_event(&ev, &watch_current, &watch_shell);
                if flags.theme || flags.background {
                    let _ = fs_tx.try_send(flags);
                }
            }
        }) {
            Ok(mut w) => {
                // Watch `current/` (for `rm -rf theme && mv next theme`,
                // `theme.generation`, `background`), `current/theme/` (for
                // in-place `colors.toml`/`shell.toml` edits), and parent dir
                // of `~/.config/omarchy/shell.toml`.
                current_watch_ok = try_watch_non_recursive(&mut w, &current_dir);
                theme_watch_ok = try_watch_non_recursive(&mut w, &theme_dir);
                if let Some(sp) = shell_parent.as_deref() {
                    shell_watch_ok = try_watch_non_recursive(&mut w, sp);
                }
                Some(w)
            }
            Err(e) => {
                tracing::warn!("theme_watch: inotify init failed ({e}); using polling fallback");
                None
            }
        };

        let mut last_bg = current_background_in(&current_dir);
        let mut last_stat = theme_stat_signature(&current_dir, &user_shell_toml);
        let mut last_fp = theme_fingerprint(&current_dir, &user_shell_toml);
        let mut pending = DirtyFlags::default();
        let mut debounce_deadline: Option<tokio::time::Instant> = None;

        let mut bg_ticker = tokio::time::interval(bg_poll);
        bg_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        bg_ticker.tick().await; // consume immediate first tick

        let mut colors_ticker = tokio::time::interval(colors_fallback_poll);
        colors_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        colors_ticker.tick().await;

        loop {
            if tx.is_closed() {
                break;
            }

            let all_watches_ok = current_watch_ok && theme_watch_ok && shell_watch_ok;
            let debounce_sleep = async {
                match debounce_deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                _ = tx.closed() => break,

                maybe_flags = fs_rx.recv() => {
                    match maybe_flags {
                        Some(f) => {
                            pending.theme |= f.theme;
                            pending.theme_dir_swapped |= f.theme_dir_swapped;
                            pending.background |= f.background;
                            debounce_deadline = Some(tokio::time::Instant::now() + debounce);
                        }
                        None => break,
                    }
                }

                _ = debounce_sleep => {
                    debounce_deadline = None;
                    let emit = std::mem::take(&mut pending);

                    if emit.theme_dir_swapped
                        && let Some(w) = watcher.as_mut()
                    {
                        // Re-attach watch to the newly moved-in `current/theme` inode
                        // so subsequent in-place `colors.toml` edits stay observed.
                        let _ = w.unwatch(&theme_dir);
                        theme_watch_ok = try_watch_non_recursive(w, &theme_dir);
                    }

                    if emit.theme {
                        let fp = theme_fingerprint(&current_dir, &user_shell_toml);
                        // Only emit when `colors.toml` is readable (avoid flashing
                        // mid-`rm -rf && mv` swap) and content actually changed.
                        if fp.1.is_some() && fp != last_fp {
                            last_fp = fp;
                            last_stat = theme_stat_signature(&current_dir, &user_shell_toml);
                            if tx.send(ThemeEvent::Theme).await.is_err() {
                                break;
                            }
                        }
                    }

                    if emit.background {
                        let next_bg = current_background_in(&current_dir);
                        if next_bg != last_bg {
                            last_bg = next_bg.clone();
                            if let Some(p) = next_bg
                                && tx.send(ThemeEvent::Background(p)).await.is_err()
                            {
                                break;
                            }
                        }
                    }
                }

                _ = bg_ticker.tick() => {
                    // Retry attaching any watch whose directory did not exist earlier.
                    if let Some(w) = watcher.as_mut() {
                        if !current_watch_ok {
                            current_watch_ok = try_watch_non_recursive(w, &current_dir);
                        }
                        if !theme_watch_ok {
                            theme_watch_ok = try_watch_non_recursive(w, &theme_dir);
                        }
                        if !shell_watch_ok
                            && let Some(sp) = shell_parent.as_deref()
                        {
                            shell_watch_ok = try_watch_non_recursive(w, sp);
                        }
                    }

                    // 5 s fallback `readlink` poll for `current/background`.
                    let next_bg = current_background_in(&current_dir);
                    if next_bg != last_bg {
                        last_bg = next_bg.clone();
                        if let Some(p) = next_bg
                            && tx.send(ThemeEvent::Background(p)).await.is_err()
                        {
                            break;
                        }
                    }

                    // 5 s fallback mtime/size check for `shell.toml` & theme files
                    // so changes still reload even if an inotify watch failed.
                    let next_stat = theme_stat_signature(&current_dir, &user_shell_toml);
                    if next_stat != last_stat {
                        last_stat = next_stat;
                        let fp = theme_fingerprint(&current_dir, &user_shell_toml);
                        if fp.1.is_some() && fp != last_fp {
                            last_fp = fp;
                            if tx.send(ThemeEvent::Theme).await.is_err() {
                                break;
                            }
                        }
                    }
                }

                _ = colors_ticker.tick(), if !all_watches_ok => {
                    let fp = theme_fingerprint(&current_dir, &user_shell_toml);
                    if fp.1.is_some() && fp != last_fp {
                        last_fp = fp;
                        last_stat = theme_stat_signature(&current_dir, &user_shell_toml);
                        if tx.send(ThemeEvent::Theme).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn load_theme_with_rounding_and_shell_scale() {
        let d = tempfile::tempdir().unwrap();
        let current = d.path().join("current");
        let theme_dir = current.join("theme");
        std::fs::create_dir_all(&theme_dir).unwrap();
        std::fs::write(
            theme_dir.join("colors.toml"),
            "background = \"#101010\"\nforeground = \"#eeeeee\"\naccent = \"#89b4fa\"\n",
        )
        .unwrap();
        std::fs::write(
            theme_dir.join("shell.toml"),
            "[font]\nbase-size = 14\n[spacing]\nscale = 1.25\n",
        )
        .unwrap();
        std::fs::write(current.join("theme.name"), "test-dark\n").unwrap();

        let user_shell = d.path().join("shell.toml");
        std::fs::write(&user_shell, "[font]\nbase-size = 15\n").unwrap();

        let t = load_theme_with_rounding(&current, Some(&user_shell), Some(6)).unwrap();
        assert_eq!(t.name, "test-dark");
        assert_eq!(t.background.to_hex(), "#101010");
        assert!((t.font_scale - 1.25).abs() < 1e-4); // 15 / 12
        assert!((t.spacing_scale - 1.25).abs() < 1e-4);
        assert_eq!(t.radius, 6.0);

        // Negative rounding clamps to 0
        let t0 = load_theme_with_rounding(&current, Some(&user_shell), Some(-4)).unwrap();
        assert_eq!(t0.radius, 0.0);
    }

    #[test]
    fn current_background_skips_video_symlink_targets() {
        let d = tempfile::tempdir().unwrap();
        let current = d.path().join("current");
        std::fs::create_dir(&current).unwrap();
        let video = d.path().join("loop.mp4");
        let img = d.path().join("wall.png");
        std::fs::write(&video, b"not a real video").unwrap();
        std::fs::write(&img, b"png").unwrap();

        let link = current.join("background");
        symlink(&video, &link).unwrap();
        assert_eq!(current_background_in(&current), None);

        std::fs::remove_file(&link).unwrap();
        symlink(&img, &link).unwrap();
        assert_eq!(
            current_background_in(&current),
            Some(std::fs::canonicalize(&img).unwrap())
        );
    }

    #[tokio::test]
    async fn watcher_detects_rm_mv_theme_swap_inplace_colors_shell_toml_and_bg_symlink() {
        let d = tempfile::tempdir().unwrap();
        let current = d.path().join("current");
        let theme = current.join("theme");
        let config_dir = d.path().join("config");
        std::fs::create_dir_all(&theme).unwrap();
        std::fs::create_dir_all(&config_dir).unwrap();

        std::fs::write(theme.join("colors.toml"), "background = \"#010101\"\n").unwrap();
        let bg1 = d.path().join("bg1.png");
        let bg2 = d.path().join("bg2.png");
        let vid = d.path().join("clip.webm");
        std::fs::write(&bg1, b"1").unwrap();
        std::fs::write(&bg2, b"2").unwrap();
        std::fs::write(&vid, b"v").unwrap();
        symlink(&bg1, current.join("background")).unwrap();

        let user_shell = config_dir.join("shell.toml");
        std::fs::write(&user_shell, "[font]\nbase-size = 12\n").unwrap();

        let mut rx = spawn_with_config(
            current.clone(),
            user_shell.clone(),
            Duration::from_millis(60),
            Duration::from_secs(60), // long poll so inotify paths are genuinely exercised
            Duration::from_secs(60),
        );
        tokio::time::sleep(Duration::from_millis(80)).await;

        // 1. In-place edit to `current/theme/colors.toml` (before any dir swap)
        std::fs::write(theme.join("colors.toml"), "background = \"#111111\"\n").unwrap();
        let ev0 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for in-place colors.toml Theme event")
            .unwrap();
        assert_eq!(ev0, ThemeEvent::Theme);

        // 2. Simulate `omarchy-theme-set`: rm -rf theme && mv next theme + write theme.generation
        let next = d.path().join("next-theme");
        std::fs::create_dir(&next).unwrap();
        std::fs::write(next.join("colors.toml"), "background = \"#222222\"\n").unwrap();
        std::fs::remove_dir_all(&theme).unwrap();
        std::fs::rename(&next, &theme).unwrap();
        std::fs::write(current.join("theme.generation"), "123-456\n").unwrap();

        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for Theme event after rm+mv")
            .unwrap();
        assert_eq!(ev, ThemeEvent::Theme);

        // 3. In-place edit to `current/theme/colors.toml` AFTER the rm+mv swap
        std::fs::write(theme.join("colors.toml"), "background = \"#333333\"\n").unwrap();
        let ev_post = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for post-swap in-place colors.toml Theme event")
            .unwrap();
        assert_eq!(ev_post, ThemeEvent::Theme);

        // 4. Symlink swap of background to bg2.png
        let tmp_link = current.join(".background.tmp");
        symlink(&bg2, &tmp_link).unwrap();
        std::fs::rename(&tmp_link, current.join("background")).unwrap();

        let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for Background event")
            .unwrap();
        assert_eq!(ev2, ThemeEvent::Background(std::fs::canonicalize(&bg2).unwrap()));

        // 5. Updating ~/.config/omarchy/shell.toml triggers Theme event
        std::fs::write(&user_shell, "[font]\nbase-size = 14\n").unwrap();
        let ev3 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for shell.toml Theme event")
            .unwrap();
        assert_eq!(ev3, ThemeEvent::Theme);

        // 6. Symlink pointing to video is skipped cleanly (no event, no crash)
        let tmp_vid = current.join(".background.vid");
        symlink(&vid, &tmp_vid).unwrap();
        std::fs::rename(&tmp_vid, current.join("background")).unwrap();
        let none = tokio::time::timeout(Duration::from_millis(250), rx.recv()).await;
        assert!(none.is_err(), "video background must not emit Background event");
    }

    #[tokio::test]
    async fn fallback_poll_detects_late_created_shell_toml() {
        let d = tempfile::tempdir().unwrap();
        let current = d.path().join("current");
        let theme = current.join("theme");
        std::fs::create_dir_all(&theme).unwrap();
        std::fs::write(theme.join("colors.toml"), "background = \"#010101\"\n").unwrap();

        // Parent dir of user_shell does NOT exist when watcher starts, so inotify
        // cannot watch it initially — the fallback poll must still catch edits!
        let missing_config_dir = d.path().join("late-config");
        let user_shell = missing_config_dir.join("shell.toml");

        let mut rx = spawn_with_config(
            current,
            user_shell.clone(),
            Duration::from_millis(40),
            Duration::from_millis(80),
            Duration::from_secs(30),
        );
        tokio::time::sleep(Duration::from_millis(60)).await;

        std::fs::create_dir_all(&missing_config_dir).unwrap();
        std::fs::write(&user_shell, "[font]\nbase-size = 16\n").unwrap();

        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("fallback poll should detect late-created shell.toml")
            .unwrap();
        assert_eq!(ev, ThemeEvent::Theme);
    }
}
