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

/// True when a source with `last_ms` needs a refresh at `now_ms` given `ttl`.
/// Returns `true` when never fetched (`<= 0`) or when the clock went backwards.
pub fn is_due(last_ms: i64, now_ms: i64, interval: Duration) -> bool {
    if last_ms <= 0 || last_ms > now_ms {
        return true;
    }
    now_ms.saturating_sub(last_ms) >= interval.as_millis() as i64
}

/// Minimum refresh interval per slow source.
pub mod ttl {
    use std::time::Duration;
    pub const GITHUB: Duration = Duration::from_secs(60);
    pub const GITHUB_STEADY: Duration = Duration::from_secs(5 * 60);
    pub const GITEA: Duration = Duration::from_secs(60);
    pub const GITEA_STEADY: Duration = Duration::from_secs(5 * 60);
    pub const EXTERNAL_IP: Duration = Duration::from_secs(15 * 60);
    pub const CI: Duration = Duration::from_secs(10 * 60);
    pub const REPO_QUANT: Duration = Duration::from_secs(5 * 60);
    pub const USAGE_LIMITS: Duration = Duration::from_secs(60);
    pub const UPSTAIRS_STALE: Duration = Duration::from_secs(20);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadence() {
        let v = |d, o, a| Visibility { dashboard_visible: d, overlay_open: o, alerts_enabled: a };
        assert_eq!(tick_interval(v(true, false, false)), Some(Duration::from_secs(3)));
        assert_eq!(tick_interval(v(false, true, false)), Some(Duration::from_secs(3)));
        assert_eq!(tick_interval(v(false, false, true)), Some(Duration::from_secs(16)));
        assert_eq!(tick_interval(v(false, false, false)), None);
    }

    #[test]
    fn due_handles_first_run_and_backwards_clock() {
        assert!(is_due(0, 10_000, Duration::from_secs(60)));
        assert!(!is_due(10_000, 69_999, Duration::from_secs(60)));
        assert!(is_due(10_000, 70_000, Duration::from_secs(60)));
        assert!(is_due(20_000, 10_000, Duration::from_secs(60)));
    }
}
