//! Module strip (UI_SPEC §4.2): 14 SectionChips, PROJECT filter tag, PRIVACY
//! tag, hint tag. Click toggles + persists. Owned by **ui-shell**.

use iced::widget::{button, row, text};
use iced::{Border, Element};
use infomarchy_core::settings::SECTION_DEFINITIONS;
use infomarchy_core::theme::font;

use super::Message;
use crate::common::{color, ViewCtx};
use crate::widgets::{MONO, MONO_BOLD};

pub fn view<'a>(ctx: ViewCtx<'a>) -> Element<'a, Message> {
    let t = ctx.theme;
    let mut chips = row![].spacing(ctx.sp(4.0));
    for (id, label) in SECTION_DEFINITIONS {
        let on = ctx.settings.section_enabled(id);
        let (fill, edge) = if on { (t.green.alpha(0.13), t.green.alpha(0.45)) } else { (t.foreground.alpha(0.035), t.foreground.alpha(0.13)) };
        let (fill, edge, radius) = (color(fill), color(edge), t.radius);
        let label = text(format!("{} {}", if on { "●" } else { "○" }, label))
            .font(if on { MONO_BOLD } else { MONO })
            .size(ctx.px(font::CAPTION))
            .color(color(if on { t.text_dim() } else { t.text_faint() }));
        chips = chips.push(
            button(label)
                .padding([ctx.sp(3.0), ctx.sp(8.0)])
                .on_press(Message::ToggleSection((*id).to_owned()))
                .style(move |_th, _st| button::Style {
                    background: Some(fill.into()),
                    border: Border { color: edge, width: 1.0, radius: radius.into() },
                    ..Default::default()
                }),
        );
    }
    let privacy = if ctx.privacy { "PRIVACY ON" } else { "PRIVACY" };
    chips = chips.push(button(text(privacy).font(MONO).size(ctx.px(font::CAPTION))).on_press(Message::TogglePrivacy));
    let hint = if ctx.keyboard_available {
        "SUPER+I HIDE DESK · SUPER+D / ESC CLOSE · 1–9, 0 MODULES · J/K SESSION · ENTER FOCUS · A CLEAR"
    } else {
        "SUPER+I HIDE DESK · SUPER+D SHOW OVER WINDOWS"
    };
    chips.push(text(hint).font(MONO).size(ctx.px(font::CAPTION)).color(color(t.text_faint()))).wrap().into()
}
