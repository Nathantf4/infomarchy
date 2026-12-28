//! Omarchy theme → iced theme + shared style fns. Owned by **ui-shell**.

use iced::theme::Palette;
use iced::Theme;
use infomarchy_core::OmarchyTheme;

use crate::common::color;

pub fn iced_theme(t: &OmarchyTheme) -> Theme {
    Theme::custom(
        format!("omarchy-{}", t.name),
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
