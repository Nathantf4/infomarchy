//! `deriveNotificationEvents(previous, sessions)` — attention episodes and
//! ended sessions with the 2-poll disappearance rule.

use infomarchy_core::{AiSession, NotificationEvent, TrackedSession};

pub fn derive_events(previous: &[TrackedSession], current: &[AiSession]) -> (Vec<NotificationEvent>, Vec<TrackedSession>) {
    let _ = (previous, current);
    (Vec::new(), Vec::new())
}
