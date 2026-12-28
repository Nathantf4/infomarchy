//! Reusable components (UI_SPEC §3). Owned by **ui-shell**; cards and charts
//! use them read-only. The versions here are minimal but correct so Wave 2
//! UI workers can build immediately; ui-shell refines visuals/animation.

pub mod card;
pub mod dot;
pub mod elide;
pub mod meter;
pub mod tag;

pub use card::card;
pub use dot::status_dot;
pub use elide::{elide_left, elide_middle, elide_right};
pub use meter::meter;
pub use tag::tag;

use iced::Font;

/// The desk font (every text is monospace). UI_SPEC §2.4.
pub const MONO: Font = Font {
    family: iced::font::Family::Name("JetBrainsMono Nerd Font"),
    ..Font::MONOSPACE
};

/// Bold variant for titles/chips.
pub const MONO_BOLD: Font = Font { weight: iced::font::Weight::Bold, ..MONO };
