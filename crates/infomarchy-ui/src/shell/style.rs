//! Omarchy theme → iced theme, system monospace font loader (`fc-match`), and
//! shared widget styles (scrollbars, module strip chips, About links).
//! Owned by **ui-shell**.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;

use iced::theme::Palette;
use iced::widget::{button, container, scrollable};
use iced::{Border, Color, Shadow, Theme};
use infomarchy_core::theme::Rgba;
use infomarchy_core::OmarchyTheme;

use crate::common::color;

/// Convert [`OmarchyTheme`] to an iced [`Theme`].
pub fn iced_theme(t: &OmarchyTheme) -> Theme {
    Theme::custom(
        format!("omarchy-{}", if t.name.is_empty() { "dark" } else { &t.name }),
        Palette {
            background: color(t.background),
            text: color(t.foreground),
            primary: color(t.accent),
            success: color(t.green),
            warning: color(t.yellow),
            danger: color(t.red),
        },
    )
}

/// Resolve Regular + Bold system monospace font files via `fc-match` (with
/// JetBrainsMono Nerd Font fallbacks) and load their bytes for `Settings.fonts`.
pub fn load_system_mono_fonts() -> Vec<Cow<'static, [u8]>> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for query in ["monospace", "monospace:bold"] {
        if let Ok(out) = Command::new("fc-match").args(["--format=%{file}", query]).output()
            && out.status.success()
        {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !p.is_empty() {
                paths.push(PathBuf::from(p));
            }
        }
    }
    for fallback in [
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Bold.ttf",
    ] {
        let p = PathBuf::from(fallback);
        if p.exists() {
            paths.push(p);
        }
    }

    let mut seen = HashSet::new();
    let mut loaded = Vec::new();
    for p in paths {
        if !seen.insert(p.clone()) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&p) {
            loaded.push(Cow::Owned(bytes));
        }
    }
    loaded
}

/// Matte-dark scrollable matching UI_SPEC §5.6 & §8:
/// rail transparent idle / `fg@0.09` hovered, scroller `cyan@0.55` idle /
/// `0.78` hovered / `1.0` dragged, pill-rounded.
pub fn scrollable_style(
    theme: &OmarchyTheme,
) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style + 'static {
    let fg = theme.foreground;
    let cyan = theme.cyan;
    let bg = theme.modal_bg();
    let border = theme.card_border();
    move |_t, status| {
        let (rail_bg, scroller_a) = match status {
            scrollable::Status::Active { .. } => (None, 0.45),
            scrollable::Status::Hovered { is_vertical_scrollbar_hovered, is_horizontal_scrollbar_hovered, .. } => {
                if is_vertical_scrollbar_hovered || is_horizontal_scrollbar_hovered {
                    (Some(color(fg.alpha(0.09)).into()), 0.78)
                } else {
                    (None, 0.55)
                }
            }
            scrollable::Status::Dragged { .. } => (Some(color(fg.alpha(0.09)).into()), 1.0),
        };
        let rail = scrollable::Rail {
            background: rail_bg,
            border: Border { radius: 4.0.into(), ..Default::default() },
            scroller: scrollable::Scroller {
                background: color(cyan.alpha(scroller_a)).into(),
                border: Border { radius: 4.0.into(), ..Default::default() },
            },
        };
        scrollable::Style {
            container: container::Style::default(),
            vertical_rail: rail,
            horizontal_rail: rail,
            gap: None,
            auto_scroll: scrollable::AutoScroll {
                background: color(bg).into(),
                border: Border { color: color(border), width: 1.0, radius: 4.0.into() },
                shadow: Shadow::default(),
                icon: color(fg),
            },
        }
    }
}

/// Section chip style (UI_SPEC §3 & §4.2):
/// selected = `green@0.13` fill / `green@0.45` border,
/// unselected = `fg@0.035` fill / `fg@0.13` border, multiplied by `opacity_mult`
/// (used for the breathing NEXT ACTIONS chip).
pub fn section_chip_style(
    theme: &OmarchyTheme,
    selected: bool,
    opacity_mult: f32,
) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    let base = if selected { theme.green } else { theme.foreground };
    let text_tone = if selected { theme.text_dim() } else { theme.text_faint() };
    let radius = theme.radius;
    let m = opacity_mult.clamp(0.1, 1.0);
    move |_t, status| {
        let (fill_a, edge_a) = match (selected, status) {
            (true, button::Status::Active) => (0.13, 0.45),
            (true, button::Status::Hovered) => (0.20, 0.70),
            (true, button::Status::Pressed) => (0.28, 0.85),
            (false, button::Status::Active) => (0.035, 0.13),
            (false, button::Status::Hovered) => (0.08, 0.28),
            (false, button::Status::Pressed) => (0.14, 0.40),
            (_, button::Status::Disabled) => (0.02, 0.08),
        };
        button::Style {
            background: Some(color(base.alpha(fill_a * m)).into()),
            text_color: color(text_tone.alpha(text_tone.a * m)),
            border: Border {
                color: color(base.alpha(edge_a * m)),
                width: 1.0,
                radius: radius.into(),
            },
            ..Default::default()
        }
    }
}

/// Privacy toggle pill style: faint neutral when off, yellow Tag when on.
pub fn privacy_chip_style(
    theme: &OmarchyTheme,
    on: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    let radius = theme.radius;
    let yellow = theme.yellow;
    let fg = theme.foreground;
    let faint = theme.text_faint();
    move |_t, status| {
        if on {
            let (fa, ea) = match status {
                button::Status::Active => (0.18, 0.50),
                button::Status::Hovered => (0.26, 0.80),
                button::Status::Pressed => (0.34, 0.95),
                button::Status::Disabled => (0.10, 0.25),
            };
            button::Style {
                background: Some(color(yellow.alpha(fa)).into()),
                text_color: color(yellow),
                border: Border { color: color(yellow.alpha(ea)), width: 1.0, radius: radius.into() },
                ..Default::default()
            }
        } else {
            let (fa, ea) = match status {
                button::Status::Active => (0.06, 0.22),
                button::Status::Hovered => (0.12, 0.40),
                button::Status::Pressed => (0.18, 0.55),
                button::Status::Disabled => (0.03, 0.10),
            };
            button::Style {
                background: Some(color(fg.alpha(fa)).into()),
                text_color: color(faint),
                border: Border { color: color(fg.alpha(ea)), width: 1.0, radius: radius.into() },
                ..Default::default()
            }
        }
    }
}

/// Link row button style inside the ABOUT modal (`InfoView.qml` AboutLink).
pub fn about_link_style(theme: &OmarchyTheme) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    let fg = theme.foreground;
    let radius = theme.radius;
    move |_t, status| {
        let (bg, edge_a) = match status {
            button::Status::Hovered => (Some(color(fg.alpha(0.10)).into()), 0.50),
            button::Status::Pressed => (Some(color(fg.alpha(0.16)).into()), 0.70),
            _ => (None, 0.25),
        };
        button::Style {
            background: bg,
            text_color: color(fg),
            border: Border { color: color(fg.alpha(edge_a)), width: 1.0, radius: radius.into() },
            ..Default::default()
        }
    }
}

/// Ghost text button style (used for footer `Infomarchy vX.Y.Z · ABOUT`).
pub fn ghost_text_button_style(
    idle: Rgba,
    hovered: Rgba,
) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    move |_t, status| {
        let tc = match status {
            button::Status::Hovered | button::Status::Pressed => color(hovered),
            _ => color(idle),
        };
        button::Style {
            background: None,
            text_color: tc,
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 0.0.into() },
            ..Default::default()
        }
    }
}
