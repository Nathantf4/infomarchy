//! 8×8 status dot.

use iced::widget::{container, space};
use iced::{Border, Element};
use infomarchy_core::theme::Rgba;

use crate::common::color;

pub fn status_dot<'a, M: 'a>(tone: Rgba, size: f32) -> Element<'a, M> {
    let c = color(tone);
    container(space().width(size).height(size))
        .style(move |_t| container::Style {
            background: Some(c.into()),
            border: Border { radius: (size / 2.0).into(), ..Default::default() },
            ..Default::default()
        })
        .into()
}
