//! Meter: label (bodySmall dim) · value (bodySmall fg, right) over a
//! `max(3, 4·fs)` px rounded bar (track `fg@0.10`, fill tone).
//! ui-shell: add the 400 ms OutCubic width tween.

use iced::widget::{column, container, row, space, text};
use iced::{Border, Element, Length};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::OmarchyTheme;

use crate::common::color;
use crate::widgets::MONO;

pub fn meter<'a, M: 'a>(theme: &OmarchyTheme, label: &str, value: &str, fraction: f32, tone: Rgba) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let h = (4.0 * theme.font_scale).max(3.0);
    let f = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    let filled = (f * 1000.0).round() as u16;
    let (track, fill) = (color(theme.meter_track()), color(tone));
    let radius = h / 2.0;
    let fill_part = container(space().height(h)).width(Length::FillPortion(filled.max(1))).style(move |_t| {
        container::Style {
            background: (filled > 0).then(|| fill.into()),
            border: Border { radius: radius.into(), ..Default::default() },
            ..Default::default()
        }
    });
    let bar = container(row![fill_part, space().width(Length::FillPortion((1000 - filled).max(1))).height(h)])
        .width(Length::Fill)
        .style(move |_t| container::Style {
            background: Some(track.into()),
            border: Border { radius: radius.into(), ..Default::default() },
            ..Default::default()
        });
    column![
        row![
            text(label.to_owned()).font(MONO).size(theme.font_px(font::BODY_SMALL)).color(color(theme.text_dim())),
            space::horizontal(),
            text(value.to_owned()).font(MONO).size(theme.font_px(font::BODY_SMALL)).color(color(theme.foreground)),
        ],
        bar,
    ]
    .spacing(spacing::XS * s)
    .into()
}
