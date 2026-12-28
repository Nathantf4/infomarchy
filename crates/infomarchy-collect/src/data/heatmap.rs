//! DST-safe local-day math (`history-time.ts`): 7 local midnights, cell
//! index `day*24 + localHour` (168 cells), `activityCellIndex`.

use chrono::{Duration, Local, LocalResult, NaiveTime, TimeZone};

/// Local midnight (epoch ms) of the day containing `ts`.
pub fn local_day_start(ts: i64) -> i64 {
    let dt = Local.timestamp_millis_opt(ts).single().unwrap_or_else(Local::now);
    let midnight = dt.date_naive().and_time(NaiveTime::MIN);
    match Local.from_local_datetime(&midnight) {
        LocalResult::Single(d) | LocalResult::Ambiguous(d, _) => d.timestamp_millis(),
        // Midnight skipped by DST: first valid instant of the day.
        LocalResult::None => Local
            .from_local_datetime(&(midnight + Duration::hours(1)))
            .earliest()
            .map(|d| d.timestamp_millis())
            .unwrap_or(ts),
    }
}

/// The `n` local day starts ending with today's, oldest first. Each step is
/// computed from the calendar date, never by subtracting 24 h.
pub fn day_starts(now: i64, n: usize) -> Vec<i64> {
    let today = Local.timestamp_millis_opt(now).single().unwrap_or_else(Local::now).date_naive();
    (0..n)
        .rev()
        .map(|back| {
            let d = today - Duration::days(back as i64);
            let ts = Local.from_local_datetime(&d.and_time(NaiveTime::MIN)).earliest().map(|x| x.timestamp_millis());
            ts.unwrap_or_else(|| local_day_start(now))
        })
        .collect()
}

/// `YYYY-MM-DD` of a local day start.
pub fn local_day_key(ts: i64) -> String {
    Local.timestamp_millis_opt(ts).single().map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

/// `activityCellIndex(ts, days)`: 0..168, or -1 outside the window.
pub fn activity_cell_index(ts: i64, days: &[i64]) -> i32 {
    let Some(day) = days.iter().rposition(|d| ts >= *d) else { return -1 };
    let end = days.get(day + 1).copied().unwrap_or(days[day] + 25 * 3_600_000);
    if ts >= end && day + 1 == days.len() && ts - days[day] >= 86_400_000 + 3_600_000 {
        return -1;
    }
    use chrono::Timelike;
    let hour = Local.timestamp_millis_opt(ts).single().map(|d| d.hour()).unwrap_or(0) as i32;
    day as i32 * 24 + hour
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seven_ascending_days() {
        let now = chrono::Utc::now().timestamp_millis();
        let d = day_starts(now, 7);
        assert_eq!(d.len(), 7);
        assert!(d.windows(2).all(|w| w[1] > w[0]));
        assert_eq!(*d.last().unwrap(), local_day_start(now));
        assert!(activity_cell_index(now, &d) >= 144);
        assert_eq!(activity_cell_index(d[0] - 1, &d), -1);
    }
}
