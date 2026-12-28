//! DST-safe local-day math (`history-time.ts` + `collector.ts` heatmap helpers):
//! 7 local midnights, cell index `day*24 + localHour` (168 cells),
//! `local_day_index`, `activity_cell_index`, `plausible_timestamp`, and
//! `bump_activity`.

use chrono::{Datelike, Duration, Local, LocalResult, NaiveDate, NaiveTime, TimeZone, Timelike};
use infomarchy_core::heatmap::{ActivityHeatmap, HEATMAP_CELLS, HEATMAP_DAYS, HEATMAP_HOURS};

/// First valid epoch ms >= `date 00:00:00` in `tz`. Handles DST midnight gaps
/// by stepping forward until a valid local instant is reached.
fn day_start_for_date<Tz: TimeZone>(tz: &Tz, date: NaiveDate) -> Option<i64> {
    let midnight = date.and_time(NaiveTime::MIN);
    match tz.from_local_datetime(&midnight) {
        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => Some(dt.timestamp_millis()),
        LocalResult::None => {
            // Midnight skipped by DST: probe forward in 15-minute increments up to 3 hours.
            for mins in (15..=180).step_by(15) {
                let candidate = midnight + Duration::minutes(mins);
                if let Some(dt) = tz.from_local_datetime(&candidate).earliest() {
                    return Some(dt.timestamp_millis());
                }
            }
            None
        }
    }
}

/// Local midnight (epoch ms) of the day containing `ts` in an arbitrary timezone.
pub fn local_day_start_in<Tz: TimeZone>(tz: &Tz, ts: i64) -> i64 {
    let Some(dt) = tz.timestamp_millis_opt(ts).single() else {
        return ts;
    };
    day_start_for_date(tz, dt.date_naive()).unwrap_or(ts)
}

/// Local midnight (epoch ms) of the day containing `ts` in the process timezone.
pub fn local_day_start(ts: i64) -> i64 {
    local_day_start_in(&Local, ts)
}

/// The `count` local day starts ending with the local day of `now`, oldest first.
/// Each step uses calendar-day arithmetic (never `- 86_400_000`), so DST days
/// naturally span 23 h or 25 h.
pub fn local_day_starts_in<Tz: TimeZone>(tz: &Tz, now: i64, count: usize) -> Vec<i64> {
    if count == 0 {
        return Vec::new();
    }
    let Some(dt) = tz.timestamp_millis_opt(now).single() else {
        return Vec::new();
    };
    let today = dt.date_naive();
    (0..count)
        .rev()
        .map(|back| {
            let d = today - Duration::days(back as i64);
            day_start_for_date(tz, d).unwrap_or_else(|| local_day_start_in(tz, now))
        })
        .collect()
}

/// The `n` local day starts ending with today's, oldest first (`history-time.ts`
/// `localDayStarts`).
pub fn day_starts(now: i64, n: usize) -> Vec<i64> {
    local_day_starts_in(&Local, now, n)
}

/// First index `i` where `starts[i]` has the same local `(Y, M, D)` as `ts` in
/// `tz`, or `-1` if no match (`history-time.ts` `localDayIndex`).
pub fn local_day_index_in<Tz: TimeZone>(tz: &Tz, ts: i64, starts: &[i64]) -> i32 {
    let Some(target) = tz.timestamp_millis_opt(ts).single().map(|d| d.date_naive()) else {
        return -1;
    };
    for (i, &start_ms) in starts.iter().enumerate() {
        if let Some(d) = tz.timestamp_millis_opt(start_ms).single().map(|x| x.date_naive())
            && d.year() == target.year()
            && d.month() == target.month()
            && d.day() == target.day()
        {
            return i as i32;
        }
    }
    -1
}

/// Process-local `localDayIndex(ts, starts)`.
pub fn local_day_index(ts: i64, starts: &[i64]) -> i32 {
    local_day_index_in(&Local, ts, starts)
}

/// `YYYY-MM-DD` of `ts` in an arbitrary timezone.
pub fn local_day_key_in<Tz: TimeZone>(tz: &Tz, ts: i64) -> String {
    tz.timestamp_millis_opt(ts)
        .single()
        .map(|d| d.date_naive().format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// `YYYY-MM-DD` of a local day start (`collector.ts` `localDayKey`).
pub fn local_day_key(ts: i64) -> String {
    local_day_key_in(&Local, ts)
}

/// `activityCellIndex(ts, days)` in an arbitrary timezone: `day * 24 + localHour`
/// (0..168), or `-1` if `days.len() != 7` or outside the 7-day window.
pub fn activity_cell_index_in<Tz: TimeZone>(tz: &Tz, ts: i64, days: &[i64]) -> i32 {
    if days.len() != HEATMAP_DAYS {
        return -1;
    }
    let day = local_day_index_in(tz, ts, days);
    if !(0..(HEATMAP_DAYS as i32)).contains(&day) {
        return -1;
    }
    let Some(hour) = tz.timestamp_millis_opt(ts).single().map(|d| d.hour() as i32) else {
        return -1;
    };
    day * (HEATMAP_HOURS as i32) + hour
}

/// Process-local `activityCellIndex(ts, days)`: 0..168, or `-1` outside the window.
pub fn activity_cell_index(ts: i64, days: &[i64]) -> i32 {
    activity_cell_index_in(&Local, ts, days)
}

/// `plausibleTimestamp(ts, now)` from `collector.ts`: rejects pre-2000 epochs
/// and timestamps more than 60 s in the future.
pub fn plausible_timestamp(ts: i64, now: i64) -> bool {
    ts > 946_684_800_000 && ts <= now.saturating_add(60_000)
}

/// Construct an empty 7×24 `ActivityHeatmap` anchored at `now`.
pub fn empty_heatmap(now: i64) -> ActivityHeatmap {
    let days = day_starts(now, HEATMAP_DAYS);
    ActivityHeatmap {
        start: days.first().copied().unwrap_or_default(),
        days,
        cells: vec![Default::default(); HEATMAP_CELLS],
    }
}

/// Increment a cell in `heatmap` for `(ts, provider)` if within `[start7, now+60s]`.
pub fn bump_activity(heatmap: &mut ActivityHeatmap, ts: i64, now: i64, provider: &str) {
    if heatmap.days.len() != HEATMAP_DAYS || heatmap.cells.len() != HEATMAP_CELLS {
        return;
    }
    let start7 = heatmap.days[0];
    if ts < start7 || ts > now.saturating_add(60_000) {
        return;
    }
    let idx = activity_cell_index(ts, &heatmap.days);
    if (0..(HEATMAP_CELLS as i32)).contains(&idx) {
        let cell = &mut heatmap.cells[idx as usize];
        cell.total = cell.total.saturating_add(1);
        *cell.by_provider.entry(provider.to_owned()).or_insert(0) += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, NaiveDateTime};

    /// Deterministic America/New_York 2026 DST timezone for unit tests (no TZ mutation / unsafe).
    /// Spring-forward: 2026-03-08 02:00 EST (07:00Z) -> 03:00 EDT (UTC-4).
    /// Fall-back:      2026-11-01 02:00 EDT (06:00Z) -> 01:00 EST (UTC-5).
    #[derive(Clone, Copy, Debug)]
    struct MockNy2026;

    impl MockNy2026 {
        fn est() -> FixedOffset {
            FixedOffset::west_opt(5 * 3600).unwrap()
        }
        fn edt() -> FixedOffset {
            FixedOffset::west_opt(4 * 3600).unwrap()
        }
        fn spring_utc() -> NaiveDateTime {
            NaiveDate::from_ymd_opt(2026, 3, 8).unwrap().and_hms_opt(7, 0, 0).unwrap()
        }
        fn fall_utc() -> NaiveDateTime {
            NaiveDate::from_ymd_opt(2026, 11, 1).unwrap().and_hms_opt(6, 0, 0).unwrap()
        }
    }

    impl TimeZone for MockNy2026 {
        type Offset = FixedOffset;

        fn from_offset(offset: &Self::Offset) -> Self {
            let _ = offset;
            MockNy2026
        }

        fn offset_from_local_date(&self, local: &NaiveDate) -> LocalResult<Self::Offset> {
            self.offset_from_local_datetime(&local.and_time(NaiveTime::MIN))
        }

        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<Self::Offset> {
            let spring_gap_start = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap().and_hms_opt(2, 0, 0).unwrap();
            let spring_gap_end = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap().and_hms_opt(3, 0, 0).unwrap();
            let fall_ambig_start = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap().and_hms_opt(1, 0, 0).unwrap();
            let fall_ambig_end = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap().and_hms_opt(2, 0, 0).unwrap();

            if *local >= spring_gap_start && *local < spring_gap_end {
                LocalResult::None
            } else if *local >= fall_ambig_start && *local < fall_ambig_end {
                LocalResult::Ambiguous(Self::edt(), Self::est())
            } else if *local >= spring_gap_end && *local < fall_ambig_start {
                LocalResult::Single(Self::edt())
            } else {
                LocalResult::Single(Self::est())
            }
        }

        fn offset_from_utc_date(&self, utc: &NaiveDate) -> Self::Offset {
            self.offset_from_utc_datetime(&utc.and_time(NaiveTime::MIN))
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> Self::Offset {
            if *utc >= Self::spring_utc() && *utc < Self::fall_utc() {
                Self::edt()
            } else {
                Self::est()
            }
        }
    }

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

    // history-time tests 1 & 2 (spring forward, 23h day)
    #[test]
    fn dst_spring_forward_23h_day_and_index() {
        let reference = chrono::DateTime::parse_from_rfc3339("2026-03-10T12:00:00-04:00")
            .unwrap()
            .timestamp_millis();
        let days = local_day_starts_in(&MockNy2026, reference, 4);
        assert_eq!(days.len(), 4);
        for &d in &days {
            let local = MockNy2026.timestamp_millis_opt(d).single().unwrap();
            assert_eq!(local.hour(), 0);
            assert_eq!(local.minute(), 0);
        }
        // days = [Mar 7, Mar 8 (23h), Mar 9, Mar 10]
        assert_eq!(days[2] - days[1], 23 * 3_600_000);
        let late_dst_day = chrono::DateTime::parse_from_rfc3339("2026-03-08T23:30:00-04:00")
            .unwrap()
            .timestamp_millis();
        assert_eq!(local_day_index_in(&MockNy2026, late_dst_day, &days), 1);
    }

    // history-time tests 3 & 4 (fall back, 25h day, ambiguous 01:xx both land in hour 1)
    #[test]
    fn dst_fall_back_25h_day_and_ambiguous_hour() {
        let reference = chrono::DateTime::parse_from_rfc3339("2026-11-03T12:00:00-05:00")
            .unwrap()
            .timestamp_millis();
        let days4 = local_day_starts_in(&MockNy2026, reference, 4);
        assert_eq!(days4.len(), 4);
        for &d in &days4 {
            let local = MockNy2026.timestamp_millis_opt(d).single().unwrap();
            assert_eq!(local.hour(), 0);
        }
        // days4 = [Oct 31, Nov 1 (25h), Nov 2, Nov 3]
        assert_eq!(days4[2] - days4[1], 25 * 3_600_000);
        let late_fall = chrono::DateTime::parse_from_rfc3339("2026-11-01T23:30:00-05:00")
            .unwrap()
            .timestamp_millis();
        assert_eq!(local_day_index_in(&MockNy2026, late_fall, &days4), 1);

        // Both 01:30 EDT and 01:30 EST map to the same day & hour 1 bucket.
        let days7 = local_day_starts_in(&MockNy2026, reference, 7);
        let first_130 = chrono::DateTime::parse_from_rfc3339("2026-11-01T01:30:00-04:00")
            .unwrap()
            .timestamp_millis();
        let second_130 = chrono::DateTime::parse_from_rfc3339("2026-11-01T01:30:00-05:00")
            .unwrap()
            .timestamp_millis();
        // Nov 1 is day index 4 in [Oct 28, 29, 30, 31, Nov 1, Nov 2, Nov 3]
        assert_eq!(activity_cell_index_in(&MockNy2026, first_130, &days7), 4 * 24 + 1);
        assert_eq!(activity_cell_index_in(&MockNy2026, second_130, &days7), 4 * 24 + 1);
    }

    // J1 & J2
    #[test]
    fn activity_cell_index_math_and_bounds() {
        let ref_ts = chrono::DateTime::parse_from_rfc3339("2026-08-27T12:00:00-04:00")
            .unwrap()
            .timestamp_millis();
        let days = local_day_starts_in(&MockNy2026, ref_ts, 7);
        // days[0] = 2026-08-21, days[3] = 2026-08-24
        assert_eq!(local_day_key_in(&MockNy2026, days[0]), "2026-08-21");
        let ts = chrono::DateTime::parse_from_rfc3339("2026-08-24T14:32:00-04:00")
            .unwrap()
            .timestamp_millis();
        assert_eq!(activity_cell_index_in(&MockNy2026, ts, &days), 3 * 24 + 14);
        assert_eq!(activity_cell_index_in(&MockNy2026, days[0] - 1, &days), -1);
        assert_eq!(activity_cell_index_in(&MockNy2026, ts, &[]), -1);
        assert_eq!(activity_cell_index_in(&MockNy2026, ts, &days[..4]), -1);
    }

    // F19
    #[test]
    fn plausible_timestamp_bounds() {
        let now = 1_788_000_000_000_i64;
        assert!(plausible_timestamp(now - 1_000, now));
        assert!(plausible_timestamp(now + 30_000, now));
        assert!(!plausible_timestamp(now + 3_600_000, now));
        assert!(!plausible_timestamp(4_093_200_000_000, now)); // year 2099
        assert!(!plausible_timestamp(0, now));
    }
}
