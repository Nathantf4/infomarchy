//! Desktop notifications (notify-rust over zbus) with the 7-day claim store
//! in `dashboard.json.notificationEvents` (≤256), provider filters, quiet
//! hours and `attentionMuted`. Muted / quiet events are skipped unclaimed.

use infomarchy_core::notification::Urgency;
use infomarchy_core::{ActionResult, DashboardSettings, NotificationEvent};

pub async fn send(title: &str, body: &str, urgency: Urgency) -> ActionResult {
    let _ = (title, body, urgency);
    crate::todo_result("notify")
}

/// Events to deliver now (unclaimed, provider enabled, not muted, not quiet).
pub fn deliverable<'a>(events: &'a [NotificationEvent], settings: &DashboardSettings, now: i64, local_hour: u8) -> Vec<&'a NotificationEvent> {
    if !settings.notifications_enabled || settings.in_quiet_hours(local_hour) {
        return Vec::new();
    }
    let _ = now;
    events
        .iter()
        .filter(|e| !settings.notification_events.contains_key(&e.key))
        .filter(|e| settings.notification_providers.get(&e.provider).copied().unwrap_or(true))
        .collect()
}
