//! JSON compatibility with the TypeScript collector's snapshot frame.
//!
//! * `fixtures/demo-snapshot.json` is `bun collector.ts --demo` output
//!   (sanitized sample data, safe to commit).
//! * Set `INFOMARCHY_REAL_SNAPSHOT=/path/to/real.json` to also check a live
//!   capture (never commit one — it contains personal data).

use infomarchy_core::{DashboardSettings, Snapshot};

const DEMO: &str = include_str!("fixtures/demo-snapshot.json");

#[test]
fn demo_fixture_parses_with_every_section() {
    let s = Snapshot::from_json(DEMO).expect("demo snapshot parses");
    assert!(s.ts > 0);
    assert!(!s.ai.sessions.is_empty(), "sessions");
    assert!(!s.ai.projects.is_empty(), "projects");
    assert!(!s.ai.usage.is_empty(), "usage");
    assert_eq!(s.ai.heatmap.cells.len(), 168, "activity heatmap");
    assert_eq!(s.ai.github.cells.len(), 168, "github heatmap");
    assert!(!s.ai.recent.is_empty(), "recent");
    assert!(s.ai.sessions.iter().any(|x| !x.hosts.is_empty()), "multiplexer hosts");
}

#[test]
fn demo_fixture_roundtrips_losslessly_through_rust_types() {
    let s = Snapshot::from_json(DEMO).unwrap();
    let again = Snapshot::from_json(&s.to_json()).unwrap();
    assert_eq!(s, again);
}

#[test]
fn ts_chunk_frames_decode() {
    let payload = serde_json::to_string(&serde_json::from_str::<serde_json::Value>(DEMO).unwrap()).unwrap();
    let (a, b) = payload.split_at(payload.len() / 2);
    let frames = format!(
        "{}\n{}\n{}\n",
        serde_json::json!({"v":1,"type":"chunk","data":a}),
        serde_json::json!({"v":1,"type":"chunk","data":b}),
        serde_json::json!({"v":1,"type":"end","chars":payload.len()}),
    );
    let s = Snapshot::from_ts_frames(&frames).expect("frames decode");
    assert_eq!(s, Snapshot::from_json(DEMO).unwrap());
    assert!(Snapshot::from_ts_frames("{\"v\":1,\"type\":\"error\"}").is_none());
}

#[test]
fn null_numbers_fall_back_to_defaults() {
    let s = Snapshot::from_json(r#"{"ts":1,"machine":{"cpu":{"pct":null,"load":[1,2,3],"cores":null},
        "net":{"dev":null,"rxRate":null},"procs":{"list":[{"pid":1,"cpu":null,"mem":5}]}},
        "ai":{"sessions":[{"pid":7,"model":null,"resources":{"gpuMemory":null}}]}}"#).unwrap();
    assert_eq!(s.machine.cpu.pct, None);
    assert_eq!(s.machine.cpu.cores, 0);
    assert_eq!(s.machine.net.dev, "");
    assert_eq!(s.machine.procs.list[0].cpu, None);
    assert_eq!(s.ai.sessions[0].resources.as_ref().unwrap().gpu_memory, None);
}

#[test]
fn real_capture_if_provided() {
    let Ok(path) = std::env::var("INFOMARCHY_REAL_SNAPSHOT") else { return };
    let text = std::fs::read_to_string(&path).expect("read real snapshot");
    let s = Snapshot::from_json(&text).expect("real snapshot parses");
    let again = Snapshot::from_json(&s.to_json()).unwrap();
    assert_eq!(s, again);
}

#[test]
fn real_dashboard_json_if_present() {
    // Read-only check against the live settings file when run on Nathan's box.
    let path = infomarchy_core::paths::dashboard_json();
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let s = DashboardSettings::from_json_lenient(&text);
    let again = DashboardSettings::from_json_lenient(&s.to_json_pretty(infomarchy_core::now_ms()));
    assert_eq!(s.sections, again.sections);
    assert_eq!(s.right_order, again.right_order);
    assert_eq!(s.ops_order, again.ops_order);
}
