//! Glass card: `bg@0.62` fill, 1 px `fg@0.14` border, radius, pad 10,
//! header TITLE (caption bold, dim, upper) + right-aligned HINT (faint).

use iced::widget::{column, container, row, space, text};
use iced::{Border, Element, Length};
use infomarchy_core::theme::{font, spacing};
use infomarchy_core::OmarchyTheme;

use crate::common::color;
use crate::widgets::{MONO, MONO_BOLD};

pub fn card<'a, M: 'a>(theme: &OmarchyTheme, title: &str, hint: &str, body: Element<'a, M>) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let header = row![
        text(title.to_uppercase()).font(MONO_BOLD).size(theme.font_px(font::CAPTION)).color(color(theme.text_dim())),
        space::horizontal(),
        text(hint.to_owned()).font(MONO).size(theme.font_px(font::CAPTION)).color(color(theme.text_faint())),
    ]
    .spacing(spacing::SM * s);
    let bg = color(theme.card_bg());
    let border = color(theme.card_border());
    let radius = theme.radius;
    container(column![header, body].spacing(spacing::MD * s))
        .padding(spacing::XL * s)
        .width(Length::Fill)
        .clip(true)
        .style(move |_t| container::Style {
            background: Some(bg.into()),
            border: Border { color: border, width: 1.0, radius: radius.into() },
            ..Default::default()
        })
        .into()
}
