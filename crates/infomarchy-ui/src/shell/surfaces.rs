//! Layer-surface bookkeeping (UI_SPEC §1.1):
//! * Desk surfaces come from `StartMode::AllScreens` (one per output).
//! * Overlay surfaces are created per toggle (`OutputOption::OutputName` per
//!   active Hyprland monitor after refreshing the live monitor list,
//!   `KeyboardInteractivity::Exclusive` ONLY on the focused monitor; falls back
//!   to `OutputOption::Active` if monitors are unknown) and removed on close so
//!   closed overlays cost 0 GPU/CPU.
//! * Tracks per-window logical sizes, Hyprland monitors, DPMS sleep & session
//!   lock state (`dpmsStatus` + `solitaryBlockedBy: ["LOCK"]`), hymission left
//!   stage reservations, and fullscreen monitor state.
//!
//! Owned by **ui-shell**.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use iced::window::Id;
use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer, NewLayerShellSettings, OutputOption};
use infomarchy_actions::hyprland::Monitor;

pub const OVERLAY_NAMESPACE: &str = "infomarchy-overlay";
/// Hard deadline on `hyprctl` subprocesses so a hung compositor query can never
/// stall overlay opening or desk updates (`P2` #76).
pub const HYPRCTL_TIMEOUT: Duration = Duration::from_millis(1500);

/// Result of one `hyprctl -j monitors` (+ optional `hyprctl -j workspaces`) poll.
#[derive(Debug, Clone, Default)]
pub struct MonitorSnapshot {
    pub monitors: Vec<Monitor>,
    /// True when at least one enabled monitor was reported AND every enabled
    /// monitor reports `dpmsStatus == false` (displays asleep).
    pub all_monitors_asleep: bool,
    /// True when Hyprland reports `LOCK` in any monitor's `solitaryBlockedBy`
    /// (`ext-session-lock` active, matching `omarchy-hyprland-session-locked`).
    pub session_locked: bool,
    /// Enabled monitor names whose active workspace currently has a fullscreen window.
    pub fullscreen_monitors: HashSet<String>,
}

#[derive(Debug, Default)]
pub struct Surfaces {
    /// Active overlay surface IDs (removed on close).
    pub overlays: HashSet<Id>,
    /// Last reported logical `(width, height)` per surface ID (desk + overlay).
    pub sizes: HashMap<Id, (u32, u32)>,
    /// Known enabled Hyprland monitors (`hyprctl -j monitors`).
    pub monitors: Vec<Monitor>,
    /// True when all enabled monitors have `dpmsStatus == false`.
    pub all_monitors_asleep: bool,
    /// True when Hyprland holds an active `ext-session-lock`.
    pub session_locked: bool,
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

    /// True when displays are asleep (DPMS off) or behind a session lock, so
    /// background desk animations and high-rate polling should suspend.
    pub fn display_suspended(&self) -> bool {
        self.all_monitors_asleep || self.session_locked
    }

    pub fn apply_monitor_snapshot(&mut self, snap: MonitorSnapshot) {
        if !snap.monitors.is_empty() {
            self.monitors = snap.monitors;
            self.all_monitors_asleep = snap.all_monitors_asleep;
            self.session_locked = snap.session_locked;
            self.fullscreen_monitors = snap.fullscreen_monitors;
        }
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

    /// Every tracked surface ID (desk + overlay) for explicit `RemoveWindow`
    /// teardown on daemon quit.
    pub fn all_window_ids(&self) -> Vec<Id> {
        let mut ids: HashSet<Id> = self.sizes.keys().copied().collect();
        ids.extend(self.overlays.iter().copied());
        ids.into_iter().collect()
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

/// Deterministic primary monitor size selector for `IpcCommand::Geometry`:
/// prefers largest area, breaking area ties toward landscape (`w >= h`) and
/// then highest width (so DP-3 2560×1440 beats portrait DP-1 1440×2560).
pub fn select_primary_size(sizes: &[(u32, u32)]) -> (u32, u32) {
    sizes
        .iter()
        .copied()
        .max_by_key(|&(w, h)| (u64::from(w) * u64::from(h), w >= h, w, h))
        .unwrap_or((1920, 1080))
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

/// Parse `hyprctl -j monitors` JSON into monitors, DPMS sleep state, session
/// lock state (`solitaryBlockedBy` contains `"LOCK"`), and `(monitor, active_ws_id)` pairs.
pub fn parse_monitors_json(raw: &str) -> (MonitorSnapshot, Vec<(String, i32)>) {
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str::<serde_json::Value>(raw) else {
        return (MonitorSnapshot::default(), Vec::new());
    };
    let mut monitors = Vec::new();
    let mut ws_pairs = Vec::new();
    let mut any_dpms_field = false;
    let mut all_dpms_off = true;
    let mut locked = false;

    for item in list {
        if item.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        if let Some(blockers) = item.get("solitaryBlockedBy").and_then(|v| v.as_array())
            && blockers.iter().any(|b| b.as_str() == Some("LOCK"))
        {
            locked = true;
        }
        if let Some(dpms) = item.get("dpmsStatus").and_then(|v| v.as_bool()) {
            any_dpms_field = true;
            if dpms {
                all_dpms_off = false;
            }
        }
        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_owned();
        if let Some(ws_id) = item
            .get("activeWorkspace")
            .and_then(|w| w.get("id"))
            .and_then(|v| v.as_i64())
        {
            ws_pairs.push((name.clone(), ws_id as i32));
        }
        monitors.push(Monitor {
            id: item.get("id").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            name,
            width: item.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            height: item.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            x: item.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            y: item.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            scale: item.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
            transform: item.get("transform").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            focused: item.get("focused").and_then(|v| v.as_bool()).unwrap_or(false),
        });
    }

    let snap = MonitorSnapshot {
        all_monitors_asleep: !monitors.is_empty() && any_dpms_field && all_dpms_off,
        session_locked: locked,
        monitors,
        fullscreen_monitors: HashSet::new(),
    };
    (snap, ws_pairs)
}

/// Parse `hyprctl -j workspaces` JSON and map `hasfullscreen` back to monitor names.
pub fn parse_fullscreen_monitors(ws_json: &str, monitor_ws: &[(String, i32)]) -> HashSet<String> {
    let Ok(serde_json::Value::Array(workspaces)) = serde_json::from_str::<serde_json::Value>(ws_json) else {
        return HashSet::new();
    };
    let fs_ids: HashSet<i32> = workspaces
        .into_iter()
        .filter(|w| w.get("hasfullscreen").and_then(|v| v.as_bool()).unwrap_or(false))
        .filter_map(|w| w.get("id").and_then(|v| v.as_i64()).map(|id| id as i32))
        .collect();
    monitor_ws
        .iter()
        .filter(|(_, ws_id)| fs_ids.contains(ws_id))
        .map(|(name, _)| name.clone())
        .collect()
}

/// Query Hyprland monitors, DPMS sleep, session lock, and (when awake & unlocked)
/// fullscreen workspaces in at most two bounded `hyprctl` calls (`HYPRCTL_TIMEOUT`).
pub async fn query_monitor_snapshot() -> MonitorSnapshot {
    let mut mon_cmd = tokio::process::Command::new("hyprctl");
    mon_cmd.args(["-j", "monitors"]).kill_on_drop(true);
    let Ok(Ok(out)) = tokio::time::timeout(HYPRCTL_TIMEOUT, mon_cmd.output()).await else {
        return MonitorSnapshot::default();
    };
    if !out.status.success() {
        return MonitorSnapshot::default();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (mut snap, ws_pairs) = parse_monitors_json(&text);
    // Skip workspace query when displays are asleep or locked — saves a subprocess!
    if !snap.all_monitors_asleep && !snap.session_locked && !ws_pairs.is_empty() {
        let mut ws_cmd = tokio::process::Command::new("hyprctl");
        ws_cmd.args(["-j", "workspaces"]).kill_on_drop(true);
        if let Ok(Ok(ws_out)) = tokio::time::timeout(HYPRCTL_TIMEOUT, ws_cmd.output()).await
            && ws_out.status.success()
        {
            let ws_text = String::from_utf8_lossy(&ws_out.stdout);
            snap.fullscreen_monitors = parse_fullscreen_monitors(&ws_text, &ws_pairs);
        }
    }
    snap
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
    let mut cmd = tokio::process::Command::new("hyprctl");
    cmd.arg("hymission-stage-state").kill_on_drop(true);
    let out = tokio::time::timeout(HYPRCTL_TIMEOUT, cmd.output()).await.ok()?.ok()?;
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
        let dp1 = Monitor { name: "DP-1".into(), width: 2560, height: 1440, scale: 1.0, transform: 3, ..Default::default() };
        assert_eq!(monitor_logical_size(&dp1), (1440, 2560));

        let dp3 = Monitor { name: "DP-3".into(), width: 2560, height: 1440, scale: 1.0, transform: 0, focused: true, ..Default::default() };
        assert_eq!(monitor_logical_size(&dp3), (2560, 1440));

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

    #[test]
    fn parse_monitors_detects_dpms_sleep_and_session_lock() {
        let raw = r#"[
            {"id":0,"name":"DP-1","width":2560,"height":1440,"scale":1,"transform":3,"focused":false,"dpmsStatus":false,"solitaryBlockedBy":["LOCK","WINDOWED"],"activeWorkspace":{"id":8}},
            {"id":1,"name":"DP-3","width":2560,"height":1440,"scale":1,"transform":0,"focused":true,"dpmsStatus":false,"solitaryBlockedBy":["LOCK"],"activeWorkspace":{"id":1}},
            {"id":2,"name":"DP-9","width":1920,"height":1080,"scale":1,"transform":0,"disabled":true,"dpmsStatus":true}
        ]"#;
        let (snap, ws) = parse_monitors_json(raw);
        assert_eq!(snap.monitors.len(), 2, "disabled monitors are skipped");
        assert!(snap.all_monitors_asleep, "all enabled monitors have dpmsStatus=false");
        assert!(snap.session_locked, "LOCK in solitaryBlockedBy marks session locked");
        assert_eq!(ws, vec![("DP-1".into(), 8), ("DP-3".into(), 1)]);

        // One awake unlocked monitor clears both flags
        let awake_raw = r#"[
            {"id":0,"name":"DP-1","width":2560,"height":1440,"scale":1,"transform":3,"focused":false,"dpmsStatus":false,"solitaryBlockedBy":["WINDOWED"],"activeWorkspace":{"id":8}},
            {"id":1,"name":"DP-3","width":2560,"height":1440,"scale":1,"transform":0,"focused":true,"dpmsStatus":true,"solitaryBlockedBy":["WINDOWED"],"activeWorkspace":{"id":1}}
        ]"#;
        let (awake, ws2) = parse_monitors_json(awake_raw);
        assert!(!awake.all_monitors_asleep);
        assert!(!awake.session_locked);
        let fs = parse_fullscreen_monitors(r#"[{"id":1,"hasfullscreen":true},{"id":8,"hasfullscreen":false}]"#, &ws2);
        assert!(fs.contains("DP-3"));
        assert!(!fs.contains("DP-1"));
    }

    #[test]
    fn primary_size_prefers_landscape_over_equal_area_portrait() {
        // DP-1 (1440x2560) and DP-3 (2560x1440) tie on area = 3,686,400
        assert_eq!(select_primary_size(&[(1440, 2560), (2560, 1440), (640, 480)]), (2560, 1440));
        assert_eq!(select_primary_size(&[(2560, 1440), (1440, 2560)]), (2560, 1440));
        assert_eq!(select_primary_size(&[(640, 480), (1440, 2560)]), (1440, 2560));
        assert_eq!(select_primary_size(&[]), (1920, 1080));
    }
}
