//! Tick cadence and per-source TTLs. UI_SPEC: 3000 ms while the dashboard
//! is visible (or overlay open), 16000 ms while hidden with alerts on,
//! stopped when hidden and alerts off.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Visibility {
    pub dashboard_visible: bool,
    pub overlay_open: bool,
    pub alerts_enabled: bool,
}

/// Interval until the next tick, or `None` = paused.
pub fn tick_interval(v: Visibility) -> Option<Duration> {
    if v.dashboard_visible || v.overlay_open {
        Some(Duration::from_millis(3000))
    } else if v.alerts_enabled {
        Some(Duration::from_millis(16000))
    } else {
        None
    }
}

/// Minimum refresh interval per slow source.
pub mod ttl {
    use std::time::Duration;
    pub const GITHUB: Duration = Duration::from_secs(60);
    pub const GITEA: Duration = Duration::from_secs(60);
    pub const EXTERNAL_IP: Duration = Duration::from_secs(15 * 60);
    pub const CI: Duration = Duration::from_secs(120);
    pub const USAGE_LIMITS: Duration = Duration::from_secs(60);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadence() {
        let v = |d, o, a| Visibility { dashboard_visible: d, overlay_open: o, alerts_enabled: a };
        assert_eq!(tick_interval(v(true, false, false)), Some(Duration::from_secs(3)));
        assert_eq!(tick_interval(v(false, false, true)), Some(Duration::from_secs(16)));
        assert_eq!(tick_interval(v(false, false, false)), None);
    }
}
