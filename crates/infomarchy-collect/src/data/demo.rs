//! Demo mode (`demoSnapshot()`): deterministic sanitized sample data. The TS
//! demo output is committed as `infomarchy-core/tests/fixtures/demo-snapshot.json`;
//! port `demoSnapshot` so `infomarchy snapshot --json --demo` matches it
//! (modulo timestamps).

use infomarchy_core::Snapshot;

/// Demo snapshot at `now`.
pub fn demo_snapshot(now: i64) -> Snapshot {
    // Until the port lands, serve the committed TS demo fixture re-stamped.
    let mut s: Snapshot =
        serde_json::from_str(include_str!("../../../infomarchy-core/tests/fixtures/demo-snapshot.json")).unwrap_or_default();
    s.ts = now;
    s.demo = true;
    s
}
