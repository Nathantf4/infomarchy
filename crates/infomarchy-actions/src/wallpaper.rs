//! Static wallpaper: decode once, cover-crop + resize per (file, output
//! size), cache RGBA. Video wallpaper paths are skipped gracefully without
//! crashing. The UI wraps [`Wallpaper`] in an
//! `iced::widget::image::Handle::from_rgba`.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use infomarchy_core::ActionResult;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// Supported static image file extensions (matching enabled `image` crate features).
const STATIC_IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp"];

/// Known video wallpaper extensions to skip gracefully (`Infomarchy.qml` `isVideo`).
const VIDEO_EXTS: &[&str] = &["mp4", "m4v", "mov", "webm", "mkv", "avi", "ogv", "flv", "wmv"];

/// Maximum byte length of a path returned by `omarchy-theme-bg-switcher`.
const MAX_SELECTOR_PATH_BYTES: usize = 4096;

/// Maximum memory budget for decoding a single wallpaper image (512 MiB).
const MAX_DECODE_ALLOC_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum cached `(path, width, height)` RGBA frames kept in memory.
const DEFAULT_CACHE_CAPACITY: usize = 8;

/// Pre-scaled RGBA8 pixels.
#[derive(Clone, PartialEq, Eq)]
pub struct Wallpaper {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Wallpaper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Wallpaper({}x{})", self.width, self.height)
    }
}

/// True when `path` has a video file extension (video wallpapers are out of
/// scope for the Rust static-wallpaper renderer and must be skipped cleanly).
pub fn is_video_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    VIDEO_EXTS.iter().any(|v| v.eq_ignore_ascii_case(ext))
}

/// True when `path` looks like a supported static image (PNG/JPEG/WebP/GIF/BMP)
/// and not a video file.
pub fn is_supported_static_image(path: &Path) -> bool {
    if is_video_path(path) {
        return false;
    }
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return true; // Extensionless files may still be valid images via magic bytes
    };
    STATIC_IMAGE_EXTS.iter().any(|v| v.eq_ignore_ascii_case(ext))
}

/// Decode `path` and cover-crop it to exactly `width`×`height`.
/// Video paths are rejected gracefully with an error before opening the decoder.
/// Blocking — call from `spawn_blocking`.
pub fn load_cover(path: &Path, width: u32, height: u32) -> anyhow::Result<Wallpaper> {
    use image::imageops::FilterType;
    if is_video_path(path) {
        anyhow::bail!("video wallpaper unsupported (skipped): {}", path.display());
    }
    let (w, h) = (width.max(1), height.max(1));
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    let img = reader.decode()?;
    let scaled = img.resize_to_fill(w, h, FilterType::Triangle).to_rgba8();
    Ok(Wallpaper { width: scaled.width(), height: scaled.height(), rgba: scaled.into_raw() })
}

/// Like [`load_cover`], returning `None` cleanly for video paths or unreadable
/// files instead of returning an error.
pub fn load_cover_optional(path: &Path, width: u32, height: u32) -> Option<Wallpaper> {
    if is_video_path(path) {
        tracing::debug!("skipping video wallpaper: {}", path.display());
        return None;
    }
    match load_cover(path, width, height) {
        Ok(wp) => Some(wp),
        Err(e) => {
            tracing::warn!("failed to load static wallpaper {}: {e}", path.display());
            None
        }
    }
}

/// Small bounded LRU cache of pre-scaled RGBA wallpapers keyed by
/// `(path, width, height)`.
#[derive(Debug)]
pub struct WallpaperCache {
    capacity: usize,
    entries: VecDeque<((PathBuf, u32, u32), Wallpaper)>,
}

impl Default for WallpaperCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CACHE_CAPACITY)
    }
}

impl WallpaperCache {
    pub fn with_capacity(capacity: usize) -> Self {
        Self { capacity: capacity.max(1), entries: VecDeque::new() }
    }

    pub fn get(&mut self, path: &Path, width: u32, height: u32) -> Option<Wallpaper> {
        let pos = self
            .entries
            .iter()
            .position(|((p, w, h), _)| p == path && *w == width && *h == height)?;
        let item = self.entries.remove(pos)?;
        let wp = item.1.clone();
        self.entries.push_front(item);
        Some(wp)
    }

    pub fn insert(&mut self, path: PathBuf, width: u32, height: u32, wp: Wallpaper) {
        if let Some(pos) = self
            .entries
            .iter()
            .position(|((p, w, h), _)| p == &path && *w == width && *h == height)
        {
            self.entries.remove(pos);
        }
        while self.entries.len() >= self.capacity {
            self.entries.pop_back();
        }
        self.entries.push_front(((path, width, height), wp));
    }

    /// Return a cached cover-cropped wallpaper or decode + cache it.
    pub fn get_or_load(&mut self, path: &Path, width: u32, height: u32) -> Option<Wallpaper> {
        let (w, h) = (width.max(1), height.max(1));
        if let Some(cached) = self.get(path, w, h) {
            return Some(cached);
        }
        let wp = load_cover_optional(path, w, h)?;
        self.insert(path.to_path_buf(), w, h, wp.clone());
        Some(wp)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Validate a wallpaper path returned by `omarchy-theme-bg-switcher`
/// (`Infomarchy.qml`: absolute, `1..=4096` bytes, no NUL/CR/LF).
pub fn valid_wallpaper_path(raw: &str) -> Option<String> {
    let selected = raw.trim();
    if selected.is_empty()
        || selected.len() > MAX_SELECTOR_PATH_BYTES
        || !selected.starts_with('/')
        || selected.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n')
    {
        return None;
    }
    Some(selected.to_owned())
}

/// `omarchy-theme-bg-switcher` → `omarchy-theme-bg-set <path>`.
pub async fn run_selector() -> ActionResult {
    run_selector_with(
        OsStr::new("omarchy-theme-bg-switcher"),
        OsStr::new("omarchy-theme-bg-set"),
        Duration::from_secs(300),
        Duration::from_secs(10),
    )
    .await
}

/// Testable implementation of [`run_selector`].
pub async fn run_selector_with(
    switcher_bin: &OsStr,
    setter_bin: &OsStr,
    switcher_timeout: Duration,
    setter_timeout: Duration,
) -> ActionResult {
    let mut sw = Command::new(switcher_bin);
    sw.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = match sw.spawn() {
        Ok(c) => c,
        Err(e) => return ActionResult::err(format!("wallpaper switcher failed: {e}")),
    };
    let mut stdout = match child.stdout.take() {
        Some(s) => s,
        None => return ActionResult::err("wallpaper switcher stdout unavailable"),
    };

    let read_res = tokio::time::timeout(switcher_timeout, async {
        let mut buf = Vec::new();
        let mut limited = (&mut stdout).take((MAX_SELECTOR_PATH_BYTES + 256) as u64);
        limited.read_to_end(&mut buf).await?;
        let status = child.wait().await?;
        Ok::<_, std::io::Error>((status, buf))
    })
    .await;

    let (status, buf) = match read_res {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => return ActionResult::err(format!("wallpaper switcher error: {e}")),
        Err(_) => {
            crate::preview::terminate_child(&mut child, Duration::from_millis(250)).await;
            return ActionResult::err("wallpaper switcher timed out");
        }
    };

    if !status.success() {
        return ActionResult::ok("wallpaper selector cancelled");
    }

    let raw = String::from_utf8_lossy(&buf);
    if raw.trim().is_empty() {
        return ActionResult::ok("wallpaper selector cancelled");
    }
    let Some(selected) = valid_wallpaper_path(&raw) else {
        return ActionResult::err("wallpaper switcher returned invalid path");
    };

    let mut set = Command::new(setter_bin);
    set.arg(&selected)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut set_child = match set.spawn() {
        Ok(c) => c,
        Err(e) => return ActionResult::err(format!("wallpaper setter failed: {e}")),
    };
    match tokio::time::timeout(setter_timeout, set_child.wait()).await {
        Ok(Ok(s)) if s.success() => ActionResult {
            ok: true,
            message: "wallpaper updated".into(),
            navigated: false,
            data: Some(serde_json::json!({ "path": selected })),
        },
        Ok(Ok(s)) => ActionResult::err(format!("omarchy-theme-bg-set exited with {s}")),
        Ok(Err(e)) => ActionResult::err(format!("omarchy-theme-bg-set error: {e}")),
        Err(_) => {
            crate::preview::terminate_child(&mut set_child, Duration::from_millis(250)).await;
            ActionResult::err("omarchy-theme-bg-set timed out")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn cover_crop_exact_size_across_static_formats() {
        let d = tempfile::tempdir().unwrap();
        let src = image::RgbaImage::from_pixel(40, 10, image::Rgba([1, 2, 3, 255]));
        for ext in ["png", "bmp", "gif", "webp"] {
            let p = d.path().join(format!("w.{ext}"));
            src.save(&p).unwrap();
            let w = load_cover(&p, 16, 16).unwrap_or_else(|e| panic!("failed {ext}: {e}"));
            assert_eq!((w.width, w.height, w.rgba.len()), (16, 16, 16 * 16 * 4));
        }
        // JPEG needs RGB8
        let jpg = d.path().join("w.jpg");
        image::RgbImage::from_pixel(40, 10, image::Rgb([10, 20, 30])).save(&jpg).unwrap();
        let w = load_cover(&jpg, 24, 12).unwrap();
        assert_eq!((w.width, w.height, w.rgba.len()), (24, 12, 24 * 12 * 4));
    }

    #[test]
    fn video_paths_are_skipped_gracefully() {
        for name in ["loop.mp4", "CLIP.WEBM", "scene.mov", "bg.mkv", "a.m4v", "b.avi"] {
            let p = Path::new("/tmp").join(name);
            assert!(is_video_path(&p), "{name} should be video");
            assert!(!is_supported_static_image(&p));
            assert!(load_cover(&p, 100, 100).is_err());
            assert!(load_cover_optional(&p, 100, 100).is_none());
        }
        assert!(!is_video_path(Path::new("/tmp/6-purpled-night.jpg")));
        assert!(is_supported_static_image(Path::new("/tmp/6-purpled-night.jpg")));
    }

    #[test]
    fn wallpaper_cache_caches_and_evicts() {
        let d = tempfile::tempdir().unwrap();
        let p1 = d.path().join("a.png");
        let p2 = d.path().join("b.png");
        let p3 = d.path().join("c.png");
        for (p, c) in [(&p1, 10u8), (&p2, 20u8), (&p3, 30u8)] {
            image::RgbaImage::from_pixel(8, 8, image::Rgba([c, c, c, 255])).save(p).unwrap();
        }
        let mut cache = WallpaperCache::with_capacity(2);
        assert!(cache.get_or_load(&p1, 4, 4).is_some());
        assert!(cache.get_or_load(&p2, 4, 4).is_some());
        assert_eq!(cache.len(), 2);
        // Touch p1 so p2 becomes LRU
        assert!(cache.get(&p1, 4, 4).is_some());
        assert!(cache.get_or_load(&p3, 4, 4).is_some());
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&p1, 4, 4).is_some());
        assert!(cache.get(&p2, 4, 4).is_none());
    }

    #[test]
    fn valid_wallpaper_path_validation() {
        assert_eq!(valid_wallpaper_path("/home/u/bg.jpg\n").as_deref(), Some("/home/u/bg.jpg"));
        assert_eq!(valid_wallpaper_path("relative/bg.jpg"), None);
        assert_eq!(valid_wallpaper_path("/tmp/a\n/tmp/b"), None);
        assert_eq!(valid_wallpaper_path(""), None);
        assert_eq!(valid_wallpaper_path(&format!("/{}", "a".repeat(4097))), None);
    }

    #[tokio::test]
    async fn run_selector_invokes_setter_with_selected_path() {
        let d = tempfile::tempdir().unwrap();
        let switcher = d.path().join("switcher");
        let setter = d.path().join("setter");
        let out = d.path().join("chosen");
        let chosen = d.path().join("wall paper.png");
        let chosen_str = chosen.to_string_lossy().into_owned();

        std::fs::write(&switcher, format!("#!/bin/sh\nprintf '%s\\n' '{}'\n", chosen_str)).unwrap();
        std::fs::write(&setter, format!("#!/bin/sh\nprintf '%s' \"$1\" > '{}'\n", out.display())).unwrap();
        std::fs::set_permissions(&switcher, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&setter, std::fs::Permissions::from_mode(0o700)).unwrap();

        let res = run_selector_with(
            switcher.as_os_str(),
            setter.as_os_str(),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .await;
        assert!(res.ok, "expected ok, got: {}", res.message);
        assert_eq!(std::fs::read_to_string(&out).unwrap(), chosen_str);
    }
}
