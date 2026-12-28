//! Overlay keyboard (UI_SPEC §6.1): Esc (top modal → about → overlay),
//! SUPER+I, SUPER+SHIFT+I (×3 in 2 s = privacy off), 1–0 sections, J/K/↑/↓
//! ring, Enter focus, A clear heat filters, R refresh. Owned by **ui-shell**.

use iced::keyboard::{key::Named, Key, Modifiers};

/// What a key press means, independent of state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAction {
    Escape,
    ToggleDashboard,
    PrivacyPress,
    ToggleSectionIndex(usize),
    RingNext,
    RingPrev,
    FocusSelected,
    ClearFilters,
    Refresh,
}

/// Section index for digit keys: 1..9 → 0..8, 0 → 9.
pub fn map_key(key: &Key, mods: Modifiers) -> Option<KeyAction> {
    match key {
        Key::Named(Named::Escape) => Some(KeyAction::Escape),
        Key::Named(Named::ArrowDown) => Some(KeyAction::RingNext),
        Key::Named(Named::ArrowUp) => Some(KeyAction::RingPrev),
        Key::Named(Named::Enter) => Some(KeyAction::FocusSelected),
        Key::Character(c) => {
            let c = c.as_str().to_ascii_lowercase();
            match c.as_str() {
                "i" if mods.logo() && mods.shift() => Some(KeyAction::PrivacyPress),
                "i" if mods.logo() => Some(KeyAction::ToggleDashboard),
                _ if mods.logo() || mods.control() || mods.alt() => None,
                "j" => Some(KeyAction::RingNext),
                "k" => Some(KeyAction::RingPrev),
                "a" => Some(KeyAction::ClearFilters),
                "r" => Some(KeyAction::Refresh),
                d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                    let n = (d.as_bytes()[0] - b'0') as usize;
                    Some(KeyAction::ToggleSectionIndex(if n == 0 { 9 } else { n - 1 }))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digit_and_super_keys() {
        assert_eq!(map_key(&Key::Character("1".into()), Modifiers::empty()), Some(KeyAction::ToggleSectionIndex(0)));
        assert_eq!(map_key(&Key::Character("0".into()), Modifiers::empty()), Some(KeyAction::ToggleSectionIndex(9)));
        assert_eq!(map_key(&Key::Character("i".into()), Modifiers::LOGO), Some(KeyAction::ToggleDashboard));
        assert_eq!(map_key(&Key::Character("I".into()), Modifiers::LOGO | Modifiers::SHIFT), Some(KeyAction::PrivacyPress));
    }
}
