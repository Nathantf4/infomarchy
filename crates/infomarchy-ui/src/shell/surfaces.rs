//! Layer-surface bookkeeping (UI_SPEC §1.1). Desk surfaces come from
//! `StartMode::AllScreens` (one per output, hotplug-aware); overlay surfaces
//! are created per toggle and removed on close. Owned by **ui-shell**.
//! TODO(ui-shell): one overlay per output, Exclusive keyboard only on the
//! focused monitor (`hyprctl -j monitors`), recreate on geometry change.

use std::collections::HashSet;

use iced::window::Id;
use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer, NewLayerShellSettings, OutputOption};

pub const OVERLAY_NAMESPACE: &str = "infomarchy-overlay";

#[derive(Debug, Default)]
pub struct Surfaces {
    pub overlays: HashSet<Id>,
}

impl Surfaces {
    pub fn is_overlay(&self, id: Id) -> bool {
        self.overlays.contains(&id)
    }
    pub fn overlay_open(&self) -> bool {
        !self.overlays.is_empty()
    }
}

/// Settings for a new overlay surface on the active output.
pub fn overlay_settings() -> NewLayerShellSettings {
    NewLayerShellSettings {
        layer: Layer::Overlay,
        anchor: Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right,
        exclusive_zone: Some(-1),
        keyboard_interactivity: KeyboardInteractivity::Exclusive,
        output_option: OutputOption::Active,
        namespace: Some(OVERLAY_NAMESPACE.into()),
        ..Default::default()
    }
}
