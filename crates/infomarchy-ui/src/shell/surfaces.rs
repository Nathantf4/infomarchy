//! Layer-surface bookkeeping (UI_SPEC §1.1):
//! * Desk surfaces come from `StartMode::AllScreens` (one per output).
//! * Overlay surfaces are created per toggle (`OutputOption::OutputName` per
//!   known monitor, `KeyboardInteractivity::Exclusive` ONLY on the focused
//!   monitor; falls back to `OutputOption::Active` if monitors are unknown)
//!   and removed on close so closed overlays cost 0 GPU/CPU.
//! * Tracks per-window logical sizes, Hyprland monitors, hymission left stage
//!   reservations, and fullscreen monitor state.
//!
//! Owned by **ui-shell**.

use std::collections::{HashMap, HashSet};

use iced::window::Id;
use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer, NewLayerShellSettings, OutputOption};
use infomarchy_actions::hyprland::Monitor;

pub const OVERLAY_NAMESPACE: &str = "infomarchy-overlay";

#[derive(Debug, Default)]
pub struct Surfaces {
    /// Active overlay surface IDs (removed on close).
    pub overlays: HashSet<Id>,
    /// Last reported logical `(width, height)` per surface ID.
    pub sizes: HashMap<Id, (u32, u32)>,
    /// Known Hyprland monitors (`hyprctl -j monitors`).
    pub monitors: Vec<Monitor>,
    /// Hymission left-edge reservation (px) per monitor name.
    pub stage_reservations: HashMap<String, f32>,
    /// Monitors whose active workspace currently has a fullscreen window.
    pub fullscreen_monitors: HashSet<String>,
}

impl Surfaces {
    pub fn is_overlay(&self, id: Id) -> bool {
        self.overlays.contains(&id)
    }

    pub fn overlay_open(&self) -> bool {
        !self.overlays.is_empty()
    }

    pub fn record_size(&mut self, id: Id, width: f32, height: f32) {
        let w = width.round().max(1.0) as u32;
        let h = height.round().max(1.0) as u32;
        self.sizes.insert(id, (w, h));
    }

    pub fn remove_window(&mut self, id: Id) {
        self.overlays.remove(&id);
        self.sizes.remove(&id);
    }

    pub fn size_of(&self, id: Id) -> Option<(u32, u32)> {
        self.sizes.get(&id).copied()
    }

    /// Unique logical sizes currently rendered across all open surfaces.
    pub fn unique_sizes(&self) -> Vec<(u32, u32)> {
        let mut out: Vec<(u32, u32)> = self.sizes.values().copied().collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Match a desk surface to its Hyprland monitor name via logical dimensions
    /// (accounting for scale and portrait transforms) and return its hymission
    /// left-band reservation in logical px.
    pub fn stage_reservation_for(&self, id: Id, is_overlay: bool) -> f32 {
        if is_overlay || self.stage_reservations.is_empty() {
            return 0.0;
        }
        let Some((w, h)) = self.size_of(id) else {
            return 0.0;
        };
        for m in &self.monitors {
            if monitor_logical_size(m) == (w, h)
                && let Some(&res) = self.stage_reservations.get(&m.name)
            {
                return res.max(0.0);
            }
        }
        0.0
    }

    /// True if every known monitor currently has a fullscreen window active
    /// (allows suspending desk animations when no overlay is open).
    pub fn all_monitors_fullscreen(&self) -> bool {
        !self.monitors.is_empty()
            && self.monitors.iter().all(|m| self.fullscreen_monitors.contains(&m.name))
    }

    /// Build `NewLayerShellSettings` for opening overlays: one per known
    /// Hyprland monitor (`Exclusive` keyboard ONLY on the focused monitor,
    /// `None` elsewhere), or a single `OutputOption::Active` overlay when
    /// monitor enumeration is unavailable.
    pub fn build_overlay_specs(&self) -> Vec<NewLayerShellSettings> {
        if self.monitors.is_empty() {
            return vec![overlay_settings()];
        }
        let focused_idx = self.monitors.iter().position(|m| m.focused).unwrap_or(0);
        self.monitors
            .iter()
            .enumerate()
            .map(|(i, m)| overlay_settings_for(Some(m.name.clone()), i == focused_idx))
            .collect()
    }
}

/// Logical `(width, height)` of a Hyprland monitor after scale and rotation
/// transform (`transform % 2 == 1` swaps width & height for 90°/270° portrait).
pub fn monitor_logical_size(m: &Monitor) -> (u32, u32) {
    let scale = if m.scale.is_finite() && m.scale > 0.05 { m.scale } else { 1.0 };
    let w = (m.width as f32 / scale).round().max(1.0) as u32;
    let h = (m.height as f32 / scale).round().max(1.0) as u32;
    if m.transform.rem_euclid(2) == 1 { (h, w) } else { (w, h) }
}

/// Settings for a new overlay surface on the active output with exclusive focus.
pub fn overlay_settings() -> NewLayerShellSettings {
    overlay_settings_for(None, true)
}

/// Settings for an overlay surface pinned to an optional named `wl_output`.
pub fn overlay_settings_for(output_name: Option<String>, exclusive_keyboard: bool) -> NewLayerShellSettings {
    NewLayerShellSettings {
        layer: Layer::Overlay,
        anchor: Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right,
        exclusive_zone: Some(-1),
        keyboard_interactivity: if exclusive_keyboard {
            KeyboardInteractivity::Exclusive
        } else {
            KeyboardInteractivity::None
        },
        output_option: match output_name {
            Some(name) => OutputOption::OutputName(name),
            None => OutputOption::Active,
        },
        namespace: Some(OVERLAY_NAMESPACE.into()),
        size: Some((0, 0)),
        ..Default::default()
    }
}

/// Parse `hyprctl hymission-stage-state` JSON (`{ screens: [{ monitor, reservation }] }`).
pub fn parse_hymission_stage_state(raw: &str) -> HashMap<String, f32> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw.trim()) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    if let Some(screens) = v.get("screens").and_then(|s| s.as_array()) {
        for s in screens {
            if let Some(name) = s.get("monitor").and_then(|m| m.as_str()) {
                let res = s
                    .get("reservation")
                    .and_then(|r| r.as_f64())
                    .unwrap_or(0.0)
                    .max(0.0) as f32;
                out.insert(name.to_owned(), res);
            }
        }
    }
    out
}

/// Poll `hyprctl hymission-stage-state` asynchronously (returns `None` if
/// hymission is absent or returns empty/invalid output so the caller can stop
/// polling and stay at ~0 % idle CPU).
pub async fn query_hymission_stage() -> Option<HashMap<String, f32>> {
    let out = tokio::process::Command::new("hyprctl")
        .arg("hymission-stage-state")
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    Some(parse_hymission_stage_state(trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_logical_size_handles_portrait_and_scale() {
        // Nathan's DP-1: 2560x1440 rotated 270 deg (transform=3) → 1440x2560
        let dp1 = Monitor { name: "DP-1".into(), width: 2560, height: 1440, scale: 1.0, transform: 3, ..Default::default() };
        assert_eq!(monitor_logical_size(&dp1), (1440, 2560));

        // Nathan's DP-3: 2560x1440 landscape
        let dp3 = Monitor { name: "DP-3".into(), width: 2560, height: 1440, scale: 1.0, transform: 0, focused: true, ..Default::default() };
        assert_eq!(monitor_logical_size(&dp3), (2560, 1440));

        // HiDPI 2x
        let hidpi = Monitor { name: "eDP-1".into(), width: 3840, height: 2160, scale: 2.0, transform: 0, ..Default::default() };
        assert_eq!(monitor_logical_size(&hidpi), (1920, 1080));
    }

    #[test]
    fn overlay_specs_exclusive_only_on_focused_monitor() {
        let s = Surfaces {
            monitors: vec![
                Monitor { name: "DP-1".into(), width: 2560, height: 1440, transform: 3, focused: false, ..Default::default() },
                Monitor { name: "DP-3".into(), width: 2560, height: 1440, transform: 0, focused: true, ..Default::default() },
                Monitor { name: "DP-2".into(), width: 640, height: 480, transform: 0, focused: false, ..Default::default() },
            ],
            ..Default::default()
        };
        let specs = s.build_overlay_specs();
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].keyboard_interactivity, KeyboardInteractivity::None);
        assert_eq!(specs[1].keyboard_interactivity, KeyboardInteractivity::Exclusive);
        assert_eq!(specs[2].keyboard_interactivity, KeyboardInteractivity::None);
    }

    #[test]
    fn hymission_reservation_parsed_and_matched() {
        let mut s = Surfaces {
            monitors: vec![Monitor { name: "DP-1".into(), width: 2560, height: 1440, transform: 3, ..Default::default() }],
            stage_reservations: parse_hymission_stage_state(r#"{"screens":[{"monitor":"DP-1","reservation":72}]}"#),
            ..Default::default()
        };
        let id = Id::unique();
        s.record_size(id, 1440.0, 2560.0);
        assert_eq!(s.stage_reservation_for(id, false), 72.0);
        assert_eq!(s.stage_reservation_for(id, true), 0.0, "overlay ignores hymission");
    }
}
