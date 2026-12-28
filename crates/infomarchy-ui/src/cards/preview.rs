//! Hover window preview (UI_SPEC §5.1):
//! 600 ms debounce → `ActionRequest::CaptureWindowPreview`, cached per window
//! address as a blurred 320×180 PNG, rendered behind the hovered card at
//! opacity 0.28 (or as a 320×180 preview popup). Forced off under privacy.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use iced::widget::{column, container, image, text};
use iced::{Border, ContentFit, Element, Length};
use infomarchy_core::theme::{font, spacing};
use infomarchy_core::ActionRequest;

use crate::common::{color, Effect, ViewCtx};
use crate::widgets::{elide_right, MONO};

/// Hover debounce before launching `window-preview` capture (ms).
pub const PREVIEW_DELAY_MS: i64 = 600;
/// Blurred thumbnail popup dimensions (logical px at scale 1).
pub const PREVIEW_WIDTH: f32 = 320.0;
pub const PREVIEW_HEIGHT: f32 = 180.0;

#[derive(Debug, Clone)]
pub struct PreviewUi {
    /// User toggle in Session Inspector (`PREVIEWS ON|OFF`). Forced off under privacy.
    pub enabled: bool,
    /// Currently hovered Hyprland client address (`0x...`).
    pub address: Option<String>,
    /// Active captured PNG for the currently hovered window.
    pub png: Option<PathBuf>,
    /// Epoch ms when hover began on `address`.
    pub hovered_at_ms: Option<i64>,
    /// Cached blurred 320×180 PNG per window address.
    pub cache: HashMap<String, PathBuf>,
    /// Address currently being captured (deduplicates concurrent requests).
    pub inflight: Option<String>,
}

impl Default for PreviewUi {
    fn default() -> Self {
        Self {
            enabled: true,
            address: None,
            png: None,
            hovered_at_ms: None,
            cache: HashMap::new(),
            inflight: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Hover(Option<String>),
    Captured { address: String, path: Option<String> },
    ToggleEnabled,
    CheckDebounce,
    Prune,
}

impl PreviewUi {
    /// Record a hover enter/exit on a session window address.
    pub fn set_hover(&mut self, address: Option<String>, now_ms: i64, privacy: bool) {
        if privacy || !self.enabled {
            self.address = None;
            self.png = None;
            self.hovered_at_ms = None;
            return;
        }
        let cleaned = address.filter(|a| !a.is_empty());
        if self.address == cleaned {
            return;
        }
        self.address = cleaned.clone();
        match cleaned {
            Some(addr) => {
                self.png = self.cache.get(&addr).cloned();
                self.hovered_at_ms = if self.png.is_none() { Some(now_ms) } else { None };
            }
            None => {
                self.png = None;
                self.hovered_at_ms = None;
            }
        }
    }

    /// True if a hover debounce timer is waiting to trigger a capture.
    pub fn has_pending_debounce(&self, privacy: bool) -> bool {
        !privacy
            && self.enabled
            && self.address.is_some()
            && self.hovered_at_ms.is_some()
            && self.png.is_none()
            && self.inflight != self.address
    }

    /// If hover has dwelled ≥ `PREVIEW_DELAY_MS` on an uncached address, return
    /// that address to capture.
    pub fn ready_to_capture(&self, now_ms: i64, privacy: bool) -> Option<String> {
        if privacy || !self.enabled {
            return None;
        }
        let addr = self.address.as_ref()?;
        if self.cache.contains_key(addr) || self.inflight.as_deref() == Some(addr.as_str()) {
            return None;
        }
        let since = self.hovered_at_ms?;
        (now_ms - since >= PREVIEW_DELAY_MS).then(|| addr.clone())
    }

    /// Trigger capture if debounce has elapsed, returning the action request.
    pub fn poll_capture(&mut self, now_ms: i64, privacy: bool) -> Option<ActionRequest> {
        let addr = self.ready_to_capture(now_ms, privacy)?;
        self.inflight = Some(addr.clone());
        Some(ActionRequest::CaptureWindowPreview { address: addr })
    }

    /// Cached blurred PNG path for `address` when previews are active and allowed.
    pub fn active_path(&self, address: &str, privacy: bool) -> Option<&Path> {
        if privacy || !self.enabled || address.is_empty() {
            return None;
        }
        self.cache.get(address).map(PathBuf::as_path)
    }

    /// Remove cached previews for windows that disappeared; returns removed paths.
    pub fn prune_missing(&mut self, live_addresses: &HashSet<&str>) -> Vec<PathBuf> {
        let mut removed = Vec::new();
        self.cache.retain(|addr, path| {
            if live_addresses.contains(addr.as_str()) {
                true
            } else {
                removed.push(path.clone());
                false
            }
        });
        if self.address.as_deref().is_some_and(|a| !live_addresses.contains(a)) {
            self.address = None;
            self.png = None;
            self.hovered_at_ms = None;
        }
        removed
    }

    /// Clear all cached preview state (privacy turned on, previews turned off, exit).
    pub fn clear_all(&mut self) -> Vec<PathBuf> {
        self.address = None;
        self.png = None;
        self.hovered_at_ms = None;
        self.inflight = None;
        self.cache.drain().map(|(_, p)| p).collect()
    }
}

pub fn update(ui: &mut PreviewUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    if ctx.privacy {
        ui.enabled = false;
        ui.clear_all();
        return Effect::None;
    }
    match msg {
        Msg::Hover(addr) => {
            ui.set_hover(addr, ctx.now_ms, ctx.privacy);
            Effect::None
        }
        Msg::Captured { address, path } => {
            if ui.inflight.as_deref() == Some(address.as_str()) {
                ui.inflight = None;
            }
            if let Some(p) = path.filter(|s| !s.is_empty()) {
                let pb = PathBuf::from(p);
                ui.cache.insert(address.clone(), pb.clone());
                if ui.address.as_deref() == Some(address.as_str()) {
                    ui.png = Some(pb);
                    ui.hovered_at_ms = None;
                }
            }
            Effect::None
        }
        Msg::ToggleEnabled => {
            ui.enabled = !ui.enabled;
            if !ui.enabled {
                ui.clear_all();
            }
            Effect::None
        }
        Msg::CheckDebounce => match ui.poll_capture(ctx.now_ms, ctx.privacy) {
            Some(req) => Effect::Action(req),
            None => Effect::None,
        },
        Msg::Prune => {
            let live: HashSet<&str> = ctx
                .snapshot
                .ai
                .sessions
                .iter()
                .filter_map(|s| s.window.as_ref().map(|w| w.address.as_str()))
                .filter(|a| !a.is_empty())
                .collect();
            ui.prune_missing(&live);
            Effect::None
        }
    }
}

/// Optional 320×180 blurred thumbnail popup widget when a hovered window has a
/// captured preview PNG and previews are enabled.
pub fn view_popup<'a, M: 'a>(
    ui: &'a PreviewUi,
    ctx: ViewCtx<'a>,
    caption: &str,
) -> Option<Element<'a, M>> {
    if ctx.privacy || !ui.enabled {
        return None;
    }
    let path = ui.png.as_ref()?;
    let fs = ctx.theme.font_scale;
    let w = (PREVIEW_WIDTH * fs).round();
    let h = (PREVIEW_HEIGHT * fs).round();
    let handle = image::Handle::from_path(path);
    let bg = color(ctx.theme.tooltip_bg());
    let border = color(ctx.theme.foreground.alpha(0.55));
    let radius = ctx.theme.radius;
    let pad = ctx.sp(spacing::SM);
    let label_px = ctx.px(font::CAPTION);
    let shown = elide_right(caption, (w - 2.0 * pad).max(40.0), label_px);

    let thumb = image(handle)
        .width(Length::Fixed(w))
        .height(Length::Fixed(h))
        .content_fit(ContentFit::Cover);
    let body = if shown.is_empty() {
        column![thumb]
    } else {
        column![
            thumb,
            text(shown).font(MONO).size(label_px).color(color(ctx.theme.text_dim())),
        ]
        .spacing(ctx.sp(spacing::XS))
    };
    Some(
        container(body)
            .padding(pad)
            .style(move |_t| container::Style {
                background: Some(bg.into()),
                border: Border { color: border, width: 1.0, radius: radius.into() },
                ..Default::default()
            })
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use infomarchy_core::{DashboardSettings, OmarchyTheme, Snapshot};

    fn dummy_ctx<'a>(
        snap: &'a Snapshot,
        settings: &'a DashboardSettings,
        theme: &'a OmarchyTheme,
        now_ms: i64,
        privacy: bool,
    ) -> ViewCtx<'a> {
        ViewCtx {
            snapshot: snap,
            settings,
            theme,
            privacy,
            keyboard_available: true,
            now_ms,
            anim: Instant::now(),
            width: 800.0,
            project_filter: None,
            selected_pid: None,
        }
    }

    #[test]
    fn debounce_fires_only_after_600ms_and_caches_result() {
        let mut ui = PreviewUi::default();
        let snap = Snapshot::default();
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();

        update(&mut ui, Msg::Hover(Some("0xabc".into())), &dummy_ctx(&snap, &settings, &theme, 1000, false));
        assert!(ui.has_pending_debounce(false));
        assert_eq!(
            update(&mut ui, Msg::CheckDebounce, &dummy_ctx(&snap, &settings, &theme, 1599, false)),
            Effect::None
        );
        assert_eq!(
            update(&mut ui, Msg::CheckDebounce, &dummy_ctx(&snap, &settings, &theme, 1600, false)),
            Effect::Action(ActionRequest::CaptureWindowPreview { address: "0xabc".into() })
        );
        // Deduplicated while in-flight
        assert_eq!(
            update(&mut ui, Msg::CheckDebounce, &dummy_ctx(&snap, &settings, &theme, 1700, false)),
            Effect::None
        );

        update(
            &mut ui,
            Msg::Captured { address: "0xabc".into(), path: Some("/run/user/1000/p.png".into()) },
            &dummy_ctx(&snap, &settings, &theme, 1750, false),
        );
        assert_eq!(ui.active_path("0xabc", false), Some(Path::new("/run/user/1000/p.png")));
        assert!(!ui.has_pending_debounce(false));
    }

    #[test]
    fn privacy_forces_previews_off_and_clears_cache() {
        let mut ui = PreviewUi::default();
        ui.cache.insert("0x1".into(), PathBuf::from("/tmp/a.png"));
        let snap = Snapshot::default();
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();

        update(&mut ui, Msg::Hover(Some("0x1".into())), &dummy_ctx(&snap, &settings, &theme, 1000, true));
        assert!(!ui.enabled);
        assert!(ui.cache.is_empty());
        assert!(ui.active_path("0x1", true).is_none());
    }

    #[test]
    fn prune_removes_vanished_windows() {
        let mut ui = PreviewUi::default();
        ui.cache.insert("0x1".into(), PathBuf::from("/tmp/1.png"));
        ui.cache.insert("0x2".into(), PathBuf::from("/tmp/2.png"));
        let live: HashSet<&str> = ["0x1"].into_iter().collect();
        let removed = ui.prune_missing(&live);
        assert_eq!(removed, vec![PathBuf::from("/tmp/2.png")]);
        assert!(ui.cache.contains_key("0x1"));
        assert!(!ui.cache.contains_key("0x2"));
    }
}
