//! Static wallpaper layer (UI_SPEC §1.2):
//! * Theme background fill (`#010101` on catppuccin-dark)
//! * Cover-cropped static wallpaper at `wallpaperOpacity` (0.32; 1.0 when
//!   SUPER+I hides the cards) with a smooth **300 ms linear fade**
//! * Pre-scaled RGBA cache per `(path, width, height)` via
//!   `infomarchy_actions::wallpaper::load_cover` (zero-flash fallback while
//!   decoding)
//! * Backdrop gestures: Overlay left-click closes topmost modal/overlay;
//!   Desk right-click and left double-click launch `omarchy-theme-bg-switcher`.
//!
//! Owned by **ui-shell**.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use iced::widget::{container, image, mouse_area, stack};
use iced::{ContentFit, Element, Length};

use super::Message;

pub const FADE_DURATION: Duration = Duration::from_millis(300);

/// 300 ms linear opacity transition matching QML `Behavior on opacity { NumberAnimation { duration: 300 } }`.
#[derive(Debug, Clone, Copy)]
pub struct WallpaperFade {
    from: f32,
    to: f32,
    started: Instant,
    duration: Duration,
}

impl WallpaperFade {
    pub fn settled(opacity: f32) -> Self {
        let o = opacity.clamp(0.0, 1.0);
        Self { from: o, to: o, started: Instant::now(), duration: Duration::ZERO }
    }

    /// Start (or retarget) a 300 ms fade from the current opacity to `target`.
    pub fn set_target(&mut self, target: f32, now: Instant) {
        let target = target.clamp(0.0, 1.0);
        if (self.to - target).abs() < 1e-4 {
            return;
        }
        let cur = self.opacity_at(now);
        self.from = cur;
        self.to = target;
        self.started = now;
        self.duration = FADE_DURATION;
    }

    /// Jump immediately (used at startup before first paint).
    pub fn jump(&mut self, target: f32) {
        let target = target.clamp(0.0, 1.0);
        self.from = target;
        self.to = target;
        self.duration = Duration::ZERO;
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        !self.duration.is_zero()
            && (self.to - self.from).abs() >= 1e-4
            && now.saturating_duration_since(self.started) < self.duration
    }

    pub fn opacity_at(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(self.started).as_secs_f32();
        let dur = self.duration.as_secs_f32();
        if dur <= 0.0 || elapsed >= dur {
            return self.to;
        }
        let t = (elapsed / dur).clamp(0.0, 1.0);
        (self.from + (self.to - self.from) * t).clamp(0.0, 1.0)
    }
}

/// Pre-scaled cover-cropped RGBA cache keyed by output `(width, height)`.
/// Keeps the previous image handle while a new wallpaper is decoding so theme
/// switches never flash a blank screen.
#[derive(Debug, Default)]
pub struct WallpaperCache {
    pub path: Option<PathBuf>,
    fallback: Option<image::Handle>,
    scaled: HashMap<(u32, u32), image::Handle>,
    in_flight: HashSet<(PathBuf, u32, u32)>,
}

impl WallpaperCache {
    pub fn new(initial: Option<PathBuf>) -> Self {
        let fallback = initial.as_ref().map(image::Handle::from_path);
        Self { path: initial, fallback, scaled: HashMap::new(), in_flight: HashSet::new() }
    }

    /// Update the active wallpaper path. Returns `true` if the path changed.
    pub fn set_path(&mut self, next: Option<PathBuf>) -> bool {
        if self.path == next {
            return false;
        }
        self.path = next.clone();
        self.scaled.clear();
        self.in_flight.clear();
        if let Some(p) = next {
            // Keep immediate path-backed fallback so it never flashes empty.
            self.fallback = Some(image::Handle::from_path(p));
        } else {
            self.fallback = None;
        }
        true
    }

    /// Return `(path, w, h)` pairs that should be decoded on a blocking thread.
    pub fn pending_decodes(&mut self, sizes: &[(u32, u32)]) -> Vec<(PathBuf, u32, u32)> {
        let Some(path) = self.path.clone() else {
            return Vec::new();
        };
        let mut jobs = Vec::new();
        for &(w, h) in sizes {
            if w == 0 || h == 0 || self.scaled.contains_key(&(w, h)) {
                continue;
            }
            let key = (path.clone(), w, h);
            if self.in_flight.insert(key.clone()) {
                jobs.push(key);
            }
        }
        jobs
    }

    /// Store a completed pre-scaled RGBA wallpaper if its path is still current.
    pub fn insert_scaled(&mut self, path: &Path, w: u32, h: u32, handle: image::Handle) {
        self.in_flight.remove(&(path.to_path_buf(), w, h));
        if self.path.as_deref() == Some(path) {
            self.scaled.insert((w, h), handle);
        }
    }

    /// Clear an in-flight entry after a failed decode.
    pub fn mark_failed(&mut self, path: &Path, w: u32, h: u32) {
        self.in_flight.remove(&(path.to_path_buf(), w, h));
    }

    /// Best available handle for a surface of size `size`.
    pub fn handle_for(&self, size: Option<(u32, u32)>) -> Option<&image::Handle> {
        if let Some(s) = size
            && let Some(h) = self.scaled.get(&s)
        {
            return Some(h);
        }
        self.fallback.as_ref()
    }
}

/// Compose theme bg fill + dimmed static wallpaper + backdrop mouse gestures +
/// foreground dashboard content.
pub fn view<'a>(
    bg: iced::Color,
    handle: Option<&image::Handle>,
    opacity: f32,
    is_overlay: bool,
    content: Element<'a, Message>,
) -> Element<'a, Message> {
    let base = container(iced::widget::space())
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_t| container::Style { background: Some(bg.into()), ..Default::default() });

    let backdrop_surface: Element<'a, Message> = {
        let fill = container(iced::widget::space()).width(Length::Fill).height(Length::Fill);
        if is_overlay {
            mouse_area(fill).on_press(Message::BackdropClick).into()
        } else {
            // Empty-desk gestures (Infomarchy.qml L382-391):
            // right single-click or left double-click → wallpaper switcher.
            mouse_area(fill)
                .on_right_press(Message::EmptyDeskBgSwitch)
                .on_double_click(Message::EmptyDeskBgSwitch)
                .into()
        }
    };

    let mut layers = stack![base];
    if let Some(h) = handle {
        layers = layers.push(
            image(h.clone())
                .content_fit(ContentFit::Cover)
                .width(Length::Fill)
                .height(Length::Fill)
                .opacity(opacity.clamp(0.0, 1.0)),
        );
    }
    layers.push(backdrop_surface).push(content).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_interpolates_linearly_over_300ms() {
        let t0 = Instant::now();
        let mut fade = WallpaperFade::settled(0.32);
        assert!(!fade.is_animating(t0));
        assert!((fade.opacity_at(t0) - 0.32).abs() < 1e-5);

        fade.set_target(1.0, t0);
        assert!(fade.is_animating(t0));
        assert!((fade.opacity_at(t0 + Duration::from_millis(150)) - 0.66).abs() < 0.01);
        assert!(!fade.is_animating(t0 + Duration::from_millis(300)));
        assert!((fade.opacity_at(t0 + Duration::from_millis(300)) - 1.0).abs() < 1e-5);

        // Retarget mid-fade picks up smoothly from intermediate value
        fade.set_target(0.32, t0 + Duration::from_millis(300));
        let mid = fade.opacity_at(t0 + Duration::from_millis(450));
        assert!((mid - 0.66).abs() < 0.01);
    }

    #[test]
    fn cache_tracks_pending_and_clears_on_path_change() {
        let mut cache = WallpaperCache::new(Some(PathBuf::from("/tmp/a.jpg")));
        let p1 = cache.pending_decodes(&[(2560, 1440), (1440, 2560)]);
        assert_eq!(p1.len(), 2);
        assert!(cache.pending_decodes(&[(2560, 1440)]).is_empty(), "dedup in-flight");
        assert!(cache.set_path(Some(PathBuf::from("/tmp/b.jpg"))));
        assert!(!cache.set_path(Some(PathBuf::from("/tmp/b.jpg"))));
        assert_eq!(cache.pending_decodes(&[(2560, 1440)]).len(), 1);
    }
}
