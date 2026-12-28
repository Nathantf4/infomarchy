//! Reusable components (UI_SPEC §3). Owned by **ui-shell**; cards and charts
//! use them read-only. Existing public signatures stay backward-compatible;
//! additive helpers (`card_with_opts`, `glow_outline`, `modal_panel`,
//! `pulsing_dot`, `hollow_dot`, `tag_button`, `tag_fixed`, `faint_tag`,
//! `meter_elided`, `mini_bar`, `usage_limit_tone`, `threshold_tone`,
//! `elide_lines`) are available for all cards/charts.

pub mod card;
pub mod dot;
pub mod elide;
pub mod meter;
pub mod tag;

pub use card::{card, card_with_opts, drag_reorder, glow_outline, modal_panel, swallow_clicks, CardOpts, DragAxis};
pub use dot::{breathe_alpha, hollow_dot, pulse_alpha, pulsing_dot, status_dot};
pub use elide::{char_width, elide_left, elide_lines, elide_middle, elide_right, fit_chars, measure_width};
pub use meter::{ease_in_out_sine, ease_out_back, ease_out_cubic, meter, meter_elided, mini_bar, threshold_tone, tween_fraction, usage_limit_tone};
pub use tag::{faint_tag, tag, tag_button, tag_fixed, tag_style};

use iced::Font;

/// The desk font (every text is monospace). UI_SPEC §2.4.
pub const MONO: Font = Font {
    family: iced::font::Family::Name("JetBrainsMono Nerd Font"),
    ..Font::MONOSPACE
};

/// Bold variant for titles/chips.
pub const MONO_BOLD: Font = Font { weight: iced::font::Weight::Bold, ..MONO };
