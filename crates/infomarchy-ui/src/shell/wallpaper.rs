//! Static wallpaper layer (UI_SPEC §1.2): theme bg fill, cover-cropped image
//! at `wallpaperOpacity` (0.32; 1.0 when cards hidden), 300 ms fade.
//! Owned by **ui-shell** (pre-scaled RGBA cache via `infomarchy_actions::wallpaper`).

use iced::widget::{container, image, stack};
use iced::{ContentFit, Element, Length};

use super::Message;

pub fn view<'a>(bg: iced::Color, handle: Option<&image::Handle>, opacity: f32, content: Element<'a, Message>) -> Element<'a, Message> {
    let base = container(iced::widget::space()).width(Length::Fill).height(Length::Fill)
        .style(move |_t| container::Style { background: Some(bg.into()), ..Default::default() });
    let mut layers = stack![base];
    if let Some(h) = handle {
        layers = layers.push(image(h.clone()).content_fit(ContentFit::Cover).width(Length::Fill).height(Length::Fill).opacity(opacity));
    }
    layers.push(content).into()
}
