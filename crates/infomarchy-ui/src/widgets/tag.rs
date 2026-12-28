//! Tag / chip: `tone@0.18` fill, 1 px `tone@0.5` border, caption bold text in tone.

use iced::widget::{container, text};
use iced::{Border, Element};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::OmarchyTheme;

use crate::common::color;
use crate::widgets::MONO_BOLD;

pub fn tag<'a, M: 'a>(theme: &OmarchyTheme, label: &str, tone: Rgba) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let (fill, edge, radius) = (color(tone.alpha(0.18)), color(tone.alpha(0.5)), theme.radius);
    container(text(label.to_owned()).font(MONO_BOLD).size(theme.font_px(font::CAPTION)).color(color(tone)))
        .padding([spacing::XS * s, spacing::MD * s])
        .style(move |_t| container::Style {
            background: Some(fill.into()),
            border: Border { color: edge, width: 1.0, radius: radius.into() },
            ..Default::default()
        })
        .into()
}
