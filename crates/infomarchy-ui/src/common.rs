//! Interfaces shared by `shell`, `cards` and `charts`. **Frozen** (architect):
//! extend by posting on the board; never break existing variants.

use std::time::Instant;

use iced::Color;
use infomarchy_core::theme::Rgba;
use infomarchy_core::{ActionRequest, DashboardSettings, OmarchyTheme, Snapshot};

/// Convert a core colour to iced.
pub fn color(c: Rgba) -> Color {
    Color { r: c.r, g: c.g, b: c.b, a: c.a }
}

/// Everything a card/chart needs to render one frame. Borrowed from shell state.
#[derive(Debug, Clone, Copy)]
pub struct ViewCtx<'a> {
    pub snapshot: &'a Snapshot,
    pub settings: &'a DashboardSettings,
    pub theme: &'a OmarchyTheme,
    /// Masks paths/IPs/logins/prompts (UI_SPEC §6.4).
    pub privacy: bool,
    /// True on the overlay (keyboard hints, search box live).
    pub keyboard_available: bool,
    /// Wall clock (epoch ms) for ages/elapsed.
    pub now_ms: i64,
    /// Animation clock (breathing / busy pulse / tweens), evaluated in view.
    pub anim: Instant,
    /// Width (logical px) available to this card.
    pub width: f32,
    /// Project filter (cyan `PROJECT · name ×` chip), repo root.
    pub project_filter: Option<&'a str>,
    /// Keyboard-ring selected session pid (J/K).
    pub selected_pid: Option<i32>,
}

impl ViewCtx<'_> {
    /// Font size token in px (e.g. `ctx.px(font::CAPTION)`).
    pub fn px(&self, mult: f32) -> f32 {
        self.theme.font_px(mult)
    }
    /// Spacing token scaled by spacing×font scale.
    pub fn sp(&self, token: f32) -> f32 {
        (token * self.theme.spacing_scale * self.theme.font_scale).round()
    }
}

/// Persisted settings mutations (applied + saved by the shell).
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsChange {
    ToggleSection(String),
    SetSection(String, bool),
    /// Snooze until epoch ms, or `-1` = dismiss; `None` = unmute.
    MuteAttention { key: String, until: Option<i64> },
    PinPrompt { key: String, pinned: bool },
    MarkChangesSeen { repo: String, fingerprint: String },
    SessionGroupCollapsed { id: String, collapsed: bool },
    MoveRight { id: String, delta: i32 },
    MoveOps { id: String, delta: i32 },
    SelectOllamaModel(String),
    NotificationProvider { provider: String, enabled: bool },
    NotificationsEnabled(bool),
    QuietHoursEnabled(bool),
    HideQuietSessions(bool),
    SessionQuietMinutes(u32),
    Privacy(bool),
}

/// What a card/chart asks the shell to do after handling a message.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Effect {
    #[default]
    None,
    /// Run a side effect (`infomarchy_actions::execute`); navigation actions close the overlay on success.
    Action(ActionRequest),
    /// Persist a settings change.
    Settings(SettingsChange),
    /// Set or clear the project filter (repo root).
    ProjectFilter(Option<String>),
    /// Collect now.
    Refresh,
    /// Close the overlay (after navigation).
    CloseOverlay,
    /// Several effects in order.
    Batch(Vec<Effect>),
}

impl Effect {
    pub fn batch(effects: impl IntoIterator<Item = Effect>) -> Self {
        let v: Vec<Effect> = effects.into_iter().filter(|e| *e != Effect::None).collect();
        match v.len() {
            0 => Effect::None,
            1 => v.into_iter().next().unwrap_or_default(),
            _ => Effect::Batch(v),
        }
    }
}
