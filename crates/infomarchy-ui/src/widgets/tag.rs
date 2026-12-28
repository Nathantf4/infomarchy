//! Tag / chip: `tone@0.18` fill, 1 px `tone@0.5` border, caption bold text in
//! `tone` (UI_SPEC §3). Used for every button-like pill across the desk.

use iced::widget::{button, container, text};
use iced::{Alignment, Border, Element, Length, Theme};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::OmarchyTheme;

use crate::common::color;
use crate::widgets::{MONO, MONO_BOLD};

/// Static non-interactive Tag pill (`tone@0.18` fill, `tone@0.5` border).
pub fn tag<'a, M: 'a>(theme: &OmarchyTheme, label: &str, tone: Rgba) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let (fill, edge, radius) = (color(tone.alpha(0.18)), color(tone.alpha(0.5)), theme.radius);
    container(
        text(label.to_owned())
            .font(MONO_BOLD)
            .size(theme.font_px(font::CAPTION))
            .color(color(tone)),
    )
    .padding([spacing::XS * s, spacing::MD * s])
    .clip(true)
    .style(move |_t| container::Style {
        background: Some(fill.into()),
        border: Border { color: edge, width: 1.0, radius: radius.into() },
        ..Default::default()
    })
    .into()
}

/// Reusable Tag button style (hover elevates fill/border; disabled dims).
pub fn tag_style(
    theme: &OmarchyTheme,
    tone: Rgba,
    dimmed: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    let radius = theme.radius;
    let base_alpha = if dimmed { 0.4 } else { 1.0 };
    move |_t, status| {
        let (fill_a, edge_a, text_a) = match status {
            button::Status::Active => (0.18 * base_alpha, 0.50 * base_alpha, tone.a * base_alpha),
            button::Status::Hovered => (0.26 * base_alpha, 0.80 * base_alpha, tone.a * base_alpha),
            button::Status::Pressed => (0.34 * base_alpha, 0.95 * base_alpha, tone.a * base_alpha),
            button::Status::Disabled => (0.10, 0.25, tone.a * 0.45),
        };
        button::Style {
            background: Some(color(tone.alpha(fill_a)).into()),
            text_color: color(tone.alpha(text_a)),
            border: Border { color: color(tone.alpha(edge_a)), width: 1.0, radius: radius.into() },
            ..Default::default()
        }
    }
}

/// Interactive Tag button. Pass `on_press: None` for a disabled visual state.
pub fn tag_button<'a, M: Clone + 'a>(
    theme: &OmarchyTheme,
    label: &str,
    tone: Rgba,
    on_press: Option<M>,
) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let dimmed = on_press.is_none();
    let txt = text(label.to_owned())
        .font(MONO_BOLD)
        .size(theme.font_px(font::CAPTION))
        .color(color(if dimmed { tone.alpha(tone.a * 0.45) } else { tone }));
    let mut b = button(txt)
        .padding([spacing::XS * s, spacing::MD * s])
        .style(tag_style(theme, tone, dimmed));
    if let Some(m) = on_press {
        b = b.on_press(m);
    }
    b.into()
}

/// Fixed-width centered Tag button (e.g. LOCAL AI `66*fs` action / `20*fs` arrows).
pub fn tag_fixed<'a, M: Clone + 'a>(
    theme: &OmarchyTheme,
    label: &str,
    tone: Rgba,
    width: f32,
    on_press: Option<M>,
) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let dimmed = on_press.is_none();
    let txt = container(
        text(label.to_owned())
            .font(MONO_BOLD)
            .size(theme.font_px(font::CAPTION))
            .color(color(if dimmed { tone.alpha(tone.a * 0.45) } else { tone })),
    )
    .width(Length::Fill)
    .align_x(Alignment::Center);
    let mut b = button(txt)
        .width(Length::Fixed(width))
        .padding([spacing::XS * s, spacing::XS * s])
        .clip(true)
        .style(tag_style(theme, tone, dimmed));
    if let Some(m) = on_press {
        b = b.on_press(m);
    }
    b.into()
}

/// Subtle neutral Tag pill used for passive strip hints (`SUPER+I HIDE DESK · ...`)
/// and idle `PRIVACY` pill matching Nathan's matte-dark screenshot.
pub fn faint_tag<'a, M: 'a>(theme: &OmarchyTheme, label: &str) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let fill = color(theme.foreground.alpha(0.06));
    let edge = color(theme.foreground.alpha(0.22));
    let radius = theme.radius;
    container(
        text(label.to_owned())
            .font(MONO)
            .size(theme.font_px(font::CAPTION))
            .color(color(theme.text_faint())),
    )
    .padding([spacing::XS * s, spacing::MD * s])
    .clip(true)
    .style(move |_t| container::Style {
        background: Some(fill.into()),
        border: Border { color: edge, width: 1.0, radius: radius.into() },
        ..Default::default()
    })
    .into()
}
