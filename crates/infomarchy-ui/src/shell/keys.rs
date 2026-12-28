//! Overlay keyboard (UI_SPEC §6.1): Esc (top modal → about → overlay),
//! SUPER+I, SUPER+SHIFT+I (×3 in 2 s = privacy off), 1–0 sections, J/K/↑/↓
//! session ring, Enter focus, A clear heat filters, R refresh. Owned by **ui-shell**.

use std::time::{Duration, Instant};

use iced::keyboard::{key::Named, Key, Modifiers};
use infomarchy_core::settings::{PRIVACY_UNLOCK_MS, PRIVACY_UNLOCK_NEEDED};

/// What a key press means, independent of state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

impl KeyAction {
    /// True for shortcuts that must fire even when a text input (such as the
    /// RECENT search box) holds focus and captured the event.
    pub fn overrides_text_input(self) -> bool {
        matches!(self, KeyAction::Escape | KeyAction::ToggleDashboard | KeyAction::PrivacyPress)
    }
}

/// Map a keyboard press to a [`KeyAction`].
/// Digit keys map `1..=9` → `0..=8`, `0` → `9` (matching `InfoSettings.definitions`).
pub fn map_key(key: &Key, mods: Modifiers) -> Option<KeyAction> {
    match key {
        Key::Named(Named::Escape) => Some(KeyAction::Escape),
        Key::Named(Named::ArrowDown) if !mods.logo() && !mods.control() && !mods.alt() => {
            Some(KeyAction::RingNext)
        }
        Key::Named(Named::ArrowUp) if !mods.logo() && !mods.control() && !mods.alt() => {
            Some(KeyAction::RingPrev)
        }
        Key::Named(Named::Enter) if !mods.logo() && !mods.control() && !mods.alt() => {
            Some(KeyAction::FocusSelected)
        }
        Key::Character(c) => {
            let c = c.as_str().to_ascii_lowercase();
            match c.as_str() {
                "i" if mods.logo() && mods.shift() => Some(KeyAction::PrivacyPress),
                "i" if mods.logo() && !mods.control() && !mods.alt() => Some(KeyAction::ToggleDashboard),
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

/// Stream-privacy unlock tracker (`InfoSettings.togglePrivacyMode` parity):
/// * When privacy is OFF, 1 press turns it ON immediately.
/// * When privacy is ON, 3 presses (restarting a 2000 ms inactivity window on
///   each press) turn it OFF. Waiting > 2000 ms resets the count to 0.
#[derive(Debug, Default, Clone)]
pub struct PrivacyUnlockTracker {
    count: u32,
    last_press: Option<Instant>,
}

impl PrivacyUnlockTracker {
    pub fn reset(&mut self) {
        self.count = 0;
        self.last_press = None;
    }

    /// Expire stale count if `PRIVACY_UNLOCK_MS` elapsed since last press.
    pub fn expire(&mut self, now: Instant) {
        if let Some(last) = self.last_press
            && now.saturating_duration_since(last) >= Duration::from_millis(PRIVACY_UNLOCK_MS)
        {
            self.reset();
        }
    }

    /// Current visible unlock count (`0`, `1`, or `2`) for the `PRIVACY ON · n/3` pill.
    pub fn display_count(&self, now: Instant) -> u32 {
        match self.last_press {
            Some(last) if now.saturating_duration_since(last) < Duration::from_millis(PRIVACY_UNLOCK_MS) => {
                self.count
            }
            _ => 0,
        }
    }

    /// True while a countdown is still pending expiration.
    pub fn is_active(&self, now: Instant) -> bool {
        self.display_count(now) > 0
    }

    /// Process one press given the current `privacy_on` state; returns the new
    /// `privacy_on` state (unchanged while waiting for the 2nd/3rd press).
    pub fn press(&mut self, privacy_on: bool, now: Instant) -> bool {
        if !privacy_on {
            self.reset();
            return true;
        }
        self.expire(now);
        let next = self.count.saturating_add(1);
        if next >= PRIVACY_UNLOCK_NEEDED {
            self.reset();
            false
        } else {
            self.count = next;
            self.last_press = Some(now);
            true
        }
    }
}

/// Circular step through a rendered list of visible session PIDs (`keyboardStep`).
pub fn step_ring(visible_pids: &[i32], current: Option<i32>, delta: i32) -> Option<i32> {
    if visible_pids.is_empty() {
        return None;
    }
    let len = visible_pids.len() as isize;
    let next_idx = match current.and_then(|p| visible_pids.iter().position(|&x| x == p)) {
        Some(idx) => ((idx as isize) + (delta as isize)).rem_euclid(len) as usize,
        None => {
            if delta >= 0 {
                0
            } else {
                visible_pids.len() - 1
            }
        }
    };
    visible_pids.get(next_idx).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digit_and_super_keys() {
        assert_eq!(map_key(&Key::Character("1".into()), Modifiers::empty()), Some(KeyAction::ToggleSectionIndex(0)));
        assert_eq!(map_key(&Key::Character("9".into()), Modifiers::empty()), Some(KeyAction::ToggleSectionIndex(8)));
        assert_eq!(map_key(&Key::Character("0".into()), Modifiers::empty()), Some(KeyAction::ToggleSectionIndex(9)));
        assert_eq!(map_key(&Key::Character("i".into()), Modifiers::LOGO), Some(KeyAction::ToggleDashboard));
        assert_eq!(map_key(&Key::Character("I".into()), Modifiers::LOGO | Modifiers::SHIFT), Some(KeyAction::PrivacyPress));
        assert_eq!(map_key(&Key::Named(Named::Escape), Modifiers::empty()), Some(KeyAction::Escape));
        assert_eq!(map_key(&Key::Character("j".into()), Modifiers::empty()), Some(KeyAction::RingNext));
        assert_eq!(map_key(&Key::Character("k".into()), Modifiers::empty()), Some(KeyAction::RingPrev));
        assert_eq!(map_key(&Key::Named(Named::ArrowDown), Modifiers::empty()), Some(KeyAction::RingNext));
        assert_eq!(map_key(&Key::Named(Named::ArrowUp), Modifiers::empty()), Some(KeyAction::RingPrev));
        assert_eq!(map_key(&Key::Named(Named::Enter), Modifiers::empty()), Some(KeyAction::FocusSelected));
        assert_eq!(map_key(&Key::Character("a".into()), Modifiers::empty()), Some(KeyAction::ClearFilters));
        assert_eq!(map_key(&Key::Character("r".into()), Modifiers::empty()), Some(KeyAction::Refresh));
        // Ctrl+R / Alt+A should not trigger bare shortcuts
        assert_eq!(map_key(&Key::Character("r".into()), Modifiers::CTRL), None);
        assert_eq!(map_key(&Key::Character("a".into()), Modifiers::ALT), None);
    }

    #[test]
    fn privacy_one_press_on_three_presses_within_2s_off() {
        let mut tracker = PrivacyUnlockTracker::default();
        let t0 = Instant::now();
        // 1 press enables immediately
        assert!(tracker.press(false, t0));
        assert_eq!(tracker.display_count(t0), 0);

        // Press 1 & 2 keep privacy on and count up
        let t1 = t0 + Duration::from_millis(100);
        assert!(tracker.press(true, t1));
        assert_eq!(tracker.display_count(t1), 1);

        let t2 = t1 + Duration::from_millis(500);
        assert!(tracker.press(true, t2));
        assert_eq!(tracker.display_count(t2), 2);

        // Press 3 within 2 s disables privacy and resets count
        let t3 = t2 + Duration::from_millis(500);
        assert!(!tracker.press(true, t3));
        assert_eq!(tracker.display_count(t3), 0);
    }

    #[test]
    fn privacy_unlock_expires_after_2s() {
        let mut tracker = PrivacyUnlockTracker::default();
        let t0 = Instant::now();
        assert!(tracker.press(true, t0));
        assert!(tracker.press(true, t0 + Duration::from_millis(400)));
        assert_eq!(tracker.display_count(t0 + Duration::from_millis(1000)), 2);

        // > 2000 ms after last press resets to 0
        let t_late = t0 + Duration::from_millis(2500);
        assert_eq!(tracker.display_count(t_late), 0);
        assert!(tracker.press(true, t_late), "expired streak starts back at 1/3");
        assert_eq!(tracker.display_count(t_late), 1);
    }

    #[test]
    fn ring_navigation_wraps() {
        let pids = [10, 20, 30];
        assert_eq!(step_ring(&pids, None, 1), Some(10));
        assert_eq!(step_ring(&pids, None, -1), Some(30));
        assert_eq!(step_ring(&pids, Some(10), 1), Some(20));
        assert_eq!(step_ring(&pids, Some(30), 1), Some(10));
        assert_eq!(step_ring(&pids, Some(10), -1), Some(30));
        assert_eq!(step_ring(&[], Some(10), 1), None);
    }
}
