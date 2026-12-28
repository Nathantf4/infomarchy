//! Live Omarchy theme: palette roles from `colors.toml` (byte-compatible with
//! `InfoModel.parseColors`), font/spacing scale from `shell.toml`, plus the
//! derived surface tokens of `InfoView.qml`. Renderer-agnostic: the UI crate
//! converts [`Rgba`] into `iced::Color`.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// sRGB colour, components 0..=1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn rgb8(r: u8, g: u8, b: u8) -> Self {
        Self { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }
    }

    /// Parse `#rrggbb` or `#rrggbbaa`.
    pub fn from_hex(s: &str) -> Option<Self> {
        let h = s.trim().strip_prefix('#')?;
        if !(h.len() == 6 || h.len() == 8) || !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
        let mut c = Self::rgb8(p(0)?, p(2)?, p(4)?);
        if h.len() == 8 {
            c.a = f32::from(p(6)?) / 255.0;
        }
        Some(c)
    }

    /// Same colour with alpha `a` (QML `Qt.alpha(c, a)`).
    pub fn alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    pub fn to_hex(self) -> String {
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!("#{:02x}{:02x}{:02x}", q(self.r), q(self.g), q(self.b))
    }
}

/// Resolved palette roles (UI_SPEC §2.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OmarchyTheme {
    pub name: String,
    pub background: Rgba,
    pub foreground: Rgba,
    pub accent: Rgba,
    pub urgent: Rgba,
    pub muted: Rgba,
    pub green: Rgba,
    pub yellow: Rgba,
    pub red: Rgba,
    pub blue: Rgba,
    pub magenta: Rgba,
    pub cyan: Rgba,
    /// `[font] base-size / 12` (user `~/.config/omarchy/shell.toml` overrides theme).
    pub font_scale: f32,
    /// `[spacing] scale`.
    pub spacing_scale: f32,
    /// `hyprctl getoption decoration:rounding` (0 on Nathan's desk).
    pub radius: f32,
    /// Monospace family (`fc-match monospace`).
    pub font_family: String,
    /// Raw lowercase keys from colors.toml (`color0`..`color15`, `cursor`, ...).
    pub raw: HashMap<String, Rgba>,
}

impl Default for OmarchyTheme {
    /// catppuccin-dark as installed on Nathan's machine (fallback if files are unreadable).
    fn default() -> Self {
        Self::from_colors_toml(
            "accent = \"#89b4fa\"\nforeground = \"#cdd6f4\"\nbackground = \"#010101\"\ncolor0 = \"#45475a\"\ncolor1 = \"#f38ba8\"\ncolor2 = \"#a6e3a1\"\ncolor3 = \"#f9e2af\"\ncolor4 = \"#89b4fa\"\ncolor5 = \"#f5c2e7\"\ncolor6 = \"#94e2d5\"\ncolor7 = \"#bac2de\"\ncolor8 = \"#585b70\"\n",
        )
    }
}

/// `^\s*([A-Za-z0-9_]+)\s*=\s*"?(#[0-9A-Fa-f]{6,8})"?` per line, key lowercased, last wins.
pub fn parse_colors(text: &str) -> HashMap<String, Rgba> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let l = line.trim_start();
        let Some(eq) = l.find('=') else { continue };
        let key = l[..eq].trim_end();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let val = l[eq + 1..].trim_start();
        let val = val.strip_prefix('"').unwrap_or(val);
        if !val.starts_with('#') {
            continue;
        }
        let hex: String = val[1..].chars().take_while(|c| c.is_ascii_hexdigit()).take(8).collect();
        let hex = match hex.len() {
            6 | 8 => hex,
            7 => hex[..6].to_owned(),
            _ => continue,
        };
        if let Some(c) = Rgba::from_hex(&format!("#{hex}")) {
            out.insert(key.to_ascii_lowercase(), c);
        }
    }
    out
}

impl OmarchyTheme {
    pub fn from_colors_toml(text: &str) -> Self {
        let raw = parse_colors(text);
        let get = |keys: &[&str]| keys.iter().find_map(|k| raw.get(*k).copied());
        let background = get(&["background"]).unwrap_or(Rgba::rgb8(0x10, 0x13, 0x15));
        let foreground = get(&["foreground", "color7"]).unwrap_or(Rgba::rgb8(0xca, 0xcc, 0xcc));
        let accent = get(&["accent", "color4"]).unwrap_or(foreground);
        let urgent = get(&["red", "color1"]).unwrap_or(Rgba::rgb8(0xf3, 0x8b, 0xa8));
        Self {
            name: String::new(),
            background,
            foreground,
            accent,
            urgent,
            muted: get(&["muted", "color8"]).unwrap_or(foreground),
            green: get(&["green", "color2"]).unwrap_or(accent),
            yellow: get(&["yellow", "color3"]).unwrap_or(foreground),
            red: get(&["red", "color1"]).unwrap_or(urgent),
            blue: get(&["blue", "color4"]).unwrap_or(accent),
            magenta: get(&["magenta", "color5"]).unwrap_or(accent),
            cyan: get(&["cyan", "color6"]).unwrap_or(accent),
            font_scale: 1.0,
            spacing_scale: 1.0,
            radius: 0.0,
            font_family: "JetBrainsMono Nerd Font".into(),
            raw,
        }
    }

    /// Load from an Omarchy `current/` dir (`theme/colors.toml`, `theme.name`,
    /// `theme/shell.toml`) plus an optional user `shell.toml` override.
    pub fn load(current_dir: &Path, user_shell_toml: Option<&Path>) -> std::io::Result<Self> {
        let colors = std::fs::read_to_string(current_dir.join("theme/colors.toml"))?;
        let mut t = Self::from_colors_toml(&colors);
        t.name = std::fs::read_to_string(current_dir.join("theme.name")).unwrap_or_default().trim().to_owned();
        let mut scale = ShellScale::default();
        if let Ok(s) = std::fs::read_to_string(current_dir.join("theme/shell.toml")) {
            scale.merge(&s);
        }
        if let Some(p) = user_shell_toml
            && let Ok(s) = std::fs::read_to_string(p)
        {
            scale.merge(&s);
        }
        t.font_scale = scale.base_size.map(|b| b / 12.0).unwrap_or(1.0);
        t.spacing_scale = scale.spacing.unwrap_or(1.0);
        Ok(t)
    }

    /// Provider → tone (`InfoModel.providerColor`).
    pub fn provider_color(&self, provider: &str) -> Rgba {
        match provider.to_ascii_lowercase().as_str() {
            "claude" | "aider" => self.yellow,
            "kimi" | "gemini" | "antigravity" | "agy" | "opencode" => self.blue,
            "codex" | "muse" | "cursor" => self.cyan,
            "grok" | "grok-bot" | "grokbot" | "copilot" => self.magenta,
            "hermes" | "ollama" | "pi" | "local" => self.green,
            _ => self.accent,
        }
    }

    /// Glass card fill `bg@0.62`.
    pub fn card_bg(&self) -> Rgba { self.background.alpha(0.62) }
    /// Card border `fg@0.14`.
    pub fn card_border(&self) -> Rgba { self.foreground.alpha(0.14) }
    /// Secondary text `fg@0.62`.
    pub fn text_dim(&self) -> Rgba { self.foreground.alpha(0.62) }
    /// Hints/meta `fg@0.38`.
    pub fn text_faint(&self) -> Rgba { self.foreground.alpha(0.38) }
    /// Meter track `fg@0.10`.
    pub fn meter_track(&self) -> Rgba { self.foreground.alpha(0.10) }
    /// Empty heat cell `fg@0.05`.
    pub fn heat_cell_base(&self) -> Rgba { self.foreground.alpha(0.05) }
    /// Modal panel `bg@0.97`.
    pub fn modal_bg(&self) -> Rgba { self.background.alpha(0.97) }
    /// Tooltip `bg@0.96`.
    pub fn tooltip_bg(&self) -> Rgba { self.background.alpha(0.96) }

    /// Font token in px: `round(12 × mult × font_scale)`.
    pub fn font_px(&self, mult: f32) -> f32 {
        (12.0 * mult * self.font_scale).round()
    }
}

/// Font sizes (multipliers of base 12): caption 10 · bodySmall 11 · body 12 ·
/// subtitle 13 · title 14 · heading 16.
pub mod font {
    pub const CAPTION: f32 = 0.833;
    pub const BODY_SMALL: f32 = 0.917;
    pub const BODY: f32 = 1.0;
    pub const SUBTITLE: f32 = 1.083;
    pub const TITLE: f32 = 1.167;
    pub const HEADING: f32 = 1.333;
}

/// Spacing tokens in logical px at scale 1 (multiply by `spacing_scale × font_scale`).
pub mod spacing {
    pub const XXS: f32 = 2.0;
    pub const XS: f32 = 3.0;
    pub const SM: f32 = 4.0;
    pub const MD: f32 = 6.0;
    pub const LG: f32 = 8.0;
    pub const XL: f32 = 10.0;
    pub const XXL: f32 = 12.0;
    pub const HUGE: f32 = 18.0;
}

#[derive(Debug, Default)]
struct ShellScale {
    base_size: Option<f32>,
    spacing: Option<f32>,
}

impl ShellScale {
    fn merge(&mut self, text: &str) {
        let Ok(v) = text.parse::<toml::Table>() else { return };
        let num = |t: Option<&toml::Value>| t.and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)));
        if let Some(b) = num(v.get("font").and_then(|f| f.get("base-size"))) {
            self.base_size = Some(b as f32);
        }
        if let Some(s) = num(v.get("spacing").and_then(|f| f.get("scale"))) {
            self.spacing = Some(s as f32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_catppuccin_and_fallbacks() {
        let t = OmarchyTheme::from_colors_toml("accent = \"#89b4fa\"\nbackground=#010101\nCOLOR1 = \"#f38ba8\" # red\nbad = 12\n");
        assert_eq!(t.background.to_hex(), "#010101");
        assert_eq!(t.red.to_hex(), "#f38ba8");
        assert_eq!(t.cyan, t.accent, "cyan falls back to accent");
        assert_eq!(t.foreground.to_hex(), "#cacccc");
        assert_eq!(t.yellow, t.foreground, "yellow falls back to foreground");
        assert_eq!(t.provider_color("claude"), t.yellow);
    }

    #[test]
    fn shell_scale_merge_user_wins() {
        let mut s = ShellScale::default();
        s.merge("[font]\nbase-size = 14\n[spacing]\nscale = 1.2\n");
        s.merge("[font]\nbase-size = 12\n");
        assert_eq!(s.base_size, Some(12.0));
        assert_eq!(s.spacing, Some(1.2));
    }
}
