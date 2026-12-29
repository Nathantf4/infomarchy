//! Headless lanes (Nathan's local customization; `headless-lanes.test.ts`):
//! `claude -p|--print`, `codex exec` detection, stat-only transcript activity,
//! `command_model`, `transcript_model`, `session_busy_state`, `headless_busy`,
//! `attach_headless_activity`, and `heavy_gpu_holders`.
//!
//! Security invariant: headless agents NEVER have `/proc/<pid>/environ` read.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use infomarchy_core::redact::{home_relative, ui_string};
use infomarchy_core::AiSession;

use crate::context::CollectContext;
use crate::data::history::{
    self, clean_session_id, file_mtime_ms, ls_names, parse_iso_ms, parse_json_bounded_depth,
    read_history_tail, read_regular_file_head,
};
use crate::data::history::codex::{codex_base_dir, codex_session_directories, CodexRollout};
use crate::data::history::claude::claude_base_dir;

/// In-memory session → last known model cache (survives tool-only transcript tails).
static SESSION_MODELS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `isHeadlessAgent(provider, argv)`:
/// - `codex`: argv contains `"exec"`
/// - `claude`: argv contains `"-p"` or `"--print"`
pub fn is_headless_agent(provider: &str, cmd: &[String]) -> bool {
    match provider {
        "codex" => cmd.iter().skip(1).any(|a| a == "exec"),
        "claude" => cmd.iter().skip(1).any(|a| a == "-p" || a == "--print"),
        _ => false,
    }
}

/// Extract `--model X`, `-m X`, or `--model=X` from argv (`commandModel`).
pub fn command_model(cmd: &[String]) -> String {
    for i in 0..cmd.len() {
        if (cmd[i] == "--model" || cmd[i] == "-m")
            && let Some(next) = cmd.get(i + 1)
            && !next.is_empty()
        {
            return ui_string(next, 96);
        }
        if let Some(val) = cmd[i].strip_prefix("--model=")
            && !val.is_empty()
        {
            return ui_string(val, 96);
        }
    }
    String::new()
}

/// Stat-only file mtime in epoch ms, or `0` if missing / not a regular file (`fileModifiedAt`).
pub fn file_modified_at(path: &Path) -> i64 {
    file_mtime_ms(path)
}

/// Extract the newest non-synthetic model name from transcript JSONL text (`transcriptModel`).
pub fn transcript_model(text: &str, provider: &str) -> String {
    let mut model = String::new();
    for line in text.split('\n') {
        if line.is_empty() {
            continue;
        }
        let Some(e) = parse_json_bounded_depth(line, 4096, 16) else {
            continue;
        };
        let val = if provider == "codex" {
            if e.get("type").and_then(|v| v.as_str()) == Some("turn_context") {
                e.get("payload")
                    .and_then(|p| p.get("model"))
                    .and_then(|m| m.as_str())
            } else {
                None
            }
        } else {
            e.get("message")
                .and_then(|m| m.get("model"))
                .and_then(|m| m.as_str())
                .or_else(|| {
                    e.get("attachment")
                        .and_then(|a| a.get("identity"))
                        .and_then(|i| i.get("modelId"))
                        .and_then(|m| m.as_str())
                })
        };
        if let Some(v) = val
            && !v.is_empty()
            && v != "<synthetic>"
        {
            model = ui_string(v, 96);
        }
    }
    model
}

/// Four-source busy resolution priority (`sessionBusyState`):
/// 1. `registry_busy` (authoritative Claude registry)
/// 2. `transcript_busy` (authoritative Cursor `turn_ended`)
/// 3. `grok` trusts `turn_busy` only (terminal title sticks on 🧠)
/// 4. Everyone else: `title_busy || turn_busy`
pub fn session_busy_state(
    provider: &str,
    registry_busy: Option<bool>,
    transcript_busy: Option<bool>,
    title_busy: bool,
    turn_busy: bool,
) -> bool {
    if let Some(rb) = registry_busy {
        return rb;
    }
    if let Some(tb) = transcript_busy {
        return tb;
    }
    if provider == "grok" {
        return turn_busy;
    }
    title_busy || turn_busy
}

/// `headlessBusy(session, activityAt, stamp)` with optional authoritative `registry_busy`.
pub fn headless_busy_with_registry(
    session: &AiSession,
    activity_at: i64,
    stamp: i64,
    registry_busy: Option<bool>,
) -> bool {
    let recent = activity_at > 0 && activity_at <= stamp && (stamp - activity_at) < 120_000;
    let cpu_pct = session.resources.as_ref().map(|r| r.cpu_pct).unwrap_or(0.0);
    let title_busy = session.busy
        || ((session.provider == "codex" || session.headless) && (recent || cpu_pct > 5.0));
    session_busy_state(&session.provider, registry_busy, None, title_busy, false)
}

/// `headlessBusy(session, activityAt, now)`.
pub fn headless_busy(session: &AiSession, activity_at: i64, now: i64) -> bool {
    headless_busy_with_registry(session, activity_at, now, None)
}

fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(path)
    }
}

fn claude_project_slug(abs_cwd: &str) -> String {
    abs_cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Testable core of `attachHeadlessActivity` with injectable directories,
/// pre-scanned Codex rollouts, and session-model cache.
pub fn attach_headless_activity_with(
    sessions: &mut [AiSession],
    claude_base: &Path,
    codex_rollouts: &HashMap<String, CodexRollout>,
    prev_session_models: &mut HashMap<String, String>,
    home: &Path,
    stamp: i64,
) {
    let mut owned: HashSet<String> = HashSet::new();
    let mut count_by_prov_cwd: HashMap<(String, String), usize> = HashMap::new();
    for s in sessions.iter() {
        for id in &s.session_ids {
            if !id.is_empty() {
                owned.insert(id.clone());
            }
        }
        if !s.session.is_empty() {
            owned.insert(s.session.clone());
        }
        *count_by_prov_cwd
            .entry((s.provider.clone(), s.cwd.clone()))
            .or_insert(0) += 1;
    }

    let home_str = home.to_string_lossy();
    for session in sessions.iter_mut() {
        if session.provider != "codex" && session.provider != "claude" {
            continue;
        }
        let mut path: Option<PathBuf> = None;

        if session.provider == "codex" {
            // 1. Direct lookup via known session ids
            for id in &session.session_ids {
                if let Some(r) = codex_rollouts.get(id) {
                    path = Some(r.path.clone());
                    break;
                }
            }
            if path.is_none() && !session.session.is_empty()
                && let Some(r) = codex_rollouts.get(&session.session)
            {
                path = Some(r.path.clone());
            }

            // 2. Unique cwd + launch-time (±120s) adoption for headless `codex exec`
            let same_cwd_count = count_by_prov_cwd
                .get(&("codex".to_owned(), session.cwd.clone()))
                .copied()
                .unwrap_or(0);
            if path.is_none() && same_cwd_count == 1 {
                let norm_cwd = home_relative(&session.cwd, &home_str);
                let matches: Vec<(&String, &CodexRollout)> = codex_rollouts
                    .iter()
                    .filter(|(id, r)| {
                        !owned.contains(*id)
                            && (r.cwd == session.cwd || r.cwd == norm_cwd)
                            && (r.started_at - session.started_at).abs() < 120_000
                    })
                    .collect();
                if matches.len() == 1 {
                    let (id, r) = matches[0];
                    path = Some(r.path.clone());
                    session.session = id.clone();
                    session.session_ids = vec![id.clone()];
                    owned.insert(id.clone());
                }
            }
        } else {
            // Claude: projects/<slug>/<id>.jsonl
            let abs_cwd = expand_tilde(&session.cwd, home);
            let slug = claude_project_slug(&abs_cwd.to_string_lossy());
            let dir = claude_base.join("projects").join(&slug);

            for id in &session.session_ids {
                let candidate = dir.join(format!("{id}.jsonl"));
                if candidate.exists() {
                    path = Some(candidate);
                    break;
                }
            }
            if path.is_none() && !session.session.is_empty() {
                let candidate = dir.join(format!("{}.jsonl", session.session));
                if candidate.exists() {
                    path = Some(candidate);
                }
            }

            // Unique cwd + launch-time (±120s) adoption for headless `claude -p`
            let same_cwd_count = count_by_prov_cwd
                .get(&("claude".to_owned(), session.cwd.clone()))
                .copied()
                .unwrap_or(0);
            if path.is_none() && session.headless && same_cwd_count == 1 {
                let mut matches = Vec::new();
                for name in ls_names(&dir) {
                    let Some(stem) = name.strip_suffix(".jsonl") else {
                        continue;
                    };
                    if clean_session_id(stem).is_empty() || owned.contains(stem) {
                        continue;
                    }
                    let full = dir.join(&name);
                    let Some(head) = read_regular_file_head(&full, 8192) else {
                        continue;
                    };
                    let first_line = head.split('\n').next().unwrap_or("");
                    let Ok(first) = serde_json::from_str::<serde_json::Value>(first_line) else {
                        continue;
                    };
                    let Some(ts) = first
                        .get("timestamp")
                        .and_then(|v| v.as_str())
                        .and_then(parse_iso_ms)
                        .or_else(|| {
                            first
                                .get("timestamp")
                                .and_then(|v| v.as_i64())
                        })
                    else {
                        continue;
                    };
                    if (ts - session.started_at).abs() < 120_000 {
                        matches.push((stem.to_owned(), full));
                    }
                }
                if matches.len() == 1 {
                    let (id, full) = matches.into_iter().next().unwrap();
                    path = Some(full);
                    session.session = id.clone();
                    session.session_ids = vec![id.clone()];
                    owned.insert(id);
                }
            }
        }

        session.activity_at = path.as_deref().map(file_modified_at).unwrap_or(0);
        session.busy = headless_busy(session, session.activity_at, stamp);

        // Activity is stat-only. Model lookup is bounded tail -> cache -> bounded head.
        if session.model.is_empty()
            && let Some(p) = &path
        {
            let tail_model = read_history_tail(p, 64 * 1024)
                .map(|t| transcript_model(&t, &session.provider))
                .unwrap_or_default();
            let resolved = if !tail_model.is_empty() {
                tail_model
            } else if let Some(cached) = prev_session_models.get(&session.session) {
                cached.clone()
            } else {
                read_regular_file_head(p, 256 * 1024)
                    .map(|h| transcript_model(&h, &session.provider))
                    .unwrap_or_default()
            };
            if !resolved.is_empty() {
                session.model = resolved;
            }
        }
        if !session.session.is_empty() && !session.model.is_empty() {
            prev_session_models.insert(session.session.clone(), session.model.clone());
        }
    }
}

/// `attachHeadlessActivity(sessions)`: fill `activity_at`, `busy`, `session`, and `model`
/// for live Claude and Codex sessions (especially headless `claude -p` / `codex exec` lanes).
pub fn attach_headless_activity(ctx: &CollectContext, sessions: &mut [AiSession]) {
    let has_codex = sessions.iter().any(|s| s.provider == "codex");
    let has_claude = sessions.iter().any(|s| s.provider == "claude");
    if !has_codex && !has_claude {
        return;
    }

    let codex_rollouts = if has_codex {
        let base = codex_base_dir(ctx);
        if base.exists() {
            codex_session_directories(&base, &ctx.home).1
        } else {
            HashMap::new()
        }
    } else {
        HashMap::new()
    };

    let claude_base = claude_base_dir(ctx);
    // P1-8: compare transcript freshness against fresh wall-clock `now` so a
    // headless lane that wrote during the current tick (after `ctx.now`) is not
    // misclassified as future/idle.
    let stamp = infomarchy_core::now_ms().max(ctx.now);
    let mut cache = SESSION_MODELS.lock().unwrap_or_else(|e| e.into_inner());
    attach_headless_activity_with(
        sessions,
        &claude_base,
        &codex_rollouts,
        &mut cache,
        &ctx.home,
        stamp,
    );
    // Keep cache bounded
    if cache.len() > 256 {
        let live: HashSet<&str> = sessions
            .iter()
            .filter(|s| !s.session.is_empty())
            .map(|s| s.session.as_str())
            .collect();
        cache.retain(|k, _| live.contains(k.as_str()));
    }
}

/// `heavyGpuHolders(records, nowSec, alive)`: attribute GPUs (`laptop:<idx>`,
/// `upstairs:0`) to active `~/quant/bin/heavy` jobs from `/tmp/heavy-<uid>/jobs/*.json`.
pub fn heavy_gpu_holders(
    records: &[serde_json::Value],
    now_sec: f64,
    alive: Option<&[String]>,
) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for rec in records {
        let Some(obj) = rec.as_object() else {
            continue;
        };
        let Some(gpu) = obj.get("gpu").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let state = obj.get("state").and_then(|v| v.as_str()).unwrap_or("");
        if state != "running" && state != "detached" {
            continue;
        }
        let heartbeat = history::json_f64(obj.get("heartbeat")).unwrap_or(0.0);
        let held = if gpu.starts_with("upstairs:")
            && let Some(alive_list) = alive
        {
            let target = format!("job-heavy-{id}");
            alive_list.iter().any(|s| s == &target)
        } else {
            state == "running" && (now_sec - heartbeat) < 240.0
        };
        if !held {
            continue;
        }
        let raw_lane = obj.get("lane").and_then(|v| v.as_str()).unwrap_or(id);
        let base_name = Path::new(raw_lane)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(raw_lane);
        let stripped = base_name.strip_prefix("recon_").unwrap_or(base_name);
        let lane = ui_string(stripped, 48);
        let entry = out.entry(gpu.to_owned()).or_default();
        if !entry.contains(&lane) {
            entry.push(lane);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::session::SessionResources;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    #[test]
    fn headless_detection_matches_ts() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(is_headless_agent("codex", &v(&["codex", "exec", "prompt"])));
        assert!(is_headless_agent("codex", &v(&["codex", "--profile", "p", "exec", "prompt"])));
        assert!(is_headless_agent("claude", &v(&["claude", "-p", "prompt"])));
        assert!(is_headless_agent("claude", &v(&["claude", "--print", "prompt"])));
        assert!(!is_headless_agent("codex", &v(&["codex", "resume"])));
        assert!(!is_headless_agent("claude", &v(&["claude"])));
    }

    // D18, D19
    #[test]
    fn command_model_and_transcript_model() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(command_model(&v(&["claude", "--model", "opus-5"])), "opus-5");
        assert_eq!(command_model(&v(&["codex", "--model=gpt-6"])), "gpt-6");
        assert_eq!(command_model(&v(&["claude", "-m", "sonnet"])), "sonnet");
        assert_eq!(command_model(&v(&["claude"])), "");

        assert_eq!(
            transcript_model(r#"{"type":"turn_context","payload":{"model":"gpt-6-codex"}}"#, "codex"),
            "gpt-6-codex"
        );
        assert_eq!(
            transcript_model(r#"{"type":"assistant","message":{"model":"example-model"}}"#, "claude"),
            "example-model"
        );
        assert_eq!(
            transcript_model(r#"{"type":"user","message":{"content":"\"model\":\"fake\""}}"#, "claude"),
            ""
        );
        assert_eq!(
            transcript_model(r#"{"type":"assistant","message":{"model":"<synthetic>"}}"#, "claude"),
            ""
        );
    }

    // G4, G5
    #[test]
    fn headless_busy_rules_and_stat_only_freshness() {
        let now = 1_788_500_000_000_i64;
        let base = AiSession {
            provider: "claude".into(),
            headless: true,
            busy: false,
            resources: Some(SessionResources { cpu_pct: 0.0, ..Default::default() }),
            ..Default::default()
        };
        assert!(headless_busy(&base, now, now));
        let mut high_cpu = base.clone();
        high_cpu.resources = Some(SessionResources { cpu_pct: 5.1, ..Default::default() });
        assert!(headless_busy(&high_cpu, 0, now));
        let mut codex = base.clone();
        codex.provider = "codex".into();
        assert!(headless_busy(&codex, now, now));
        assert!(!headless_busy(&base, 0, now));
        let mut interactive = base.clone();
        interactive.headless = false;
        assert!(!headless_busy(&interactive, now, now));
        // Authoritative registry idle vetoes busy
        assert!(!headless_busy_with_registry(&base, now, now, Some(false)));

        // Stat-only freshness bounded to 2 minutes
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("activity.jsonl");
        std::fs::write(&p, "not JSON").unwrap();
        let stamp_now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
        let at = file_modified_at(&p);
        assert!(at > 0);
        // Backdate in comparison: at is ~stamp_now; check 119s later vs 121s later
        assert!(headless_busy(&codex, at, at + 119_000));
        assert!(!headless_busy(&codex, at, at + 121_000));
        assert!(!headless_busy(&codex, stamp_now + 10_000, stamp_now));
        assert_eq!(file_modified_at(&dir.path().join("missing")), 0);
    }

    // Headless Claude without history adopts launch transcript and gets activity + model
    #[test]
    fn headless_claude_adopts_launch_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = "/tmp/recon_test_lane";
        let id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let slug = claude_project_slug(cwd);
        let pdir = dir.path().join("projects").join(&slug);
        std::fs::create_dir_all(&pdir).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
        let iso = chrono::DateTime::from_timestamp_millis(now).unwrap().to_rfc3339();
        std::fs::write(
            pdir.join(format!("{id}.jsonl")),
            serde_json::json!({"timestamp": iso, "message": {"model": "example-model"}}).to_string()
                + "\n",
        )
        .unwrap();

        let mut sessions = vec![AiSession {
            provider: "claude".into(),
            cwd: cwd.into(),
            started_at: now,
            headless: true,
            resources: Some(SessionResources::default()),
            ..Default::default()
        }];
        let mut models = HashMap::new();
        attach_headless_activity_with(
            &mut sessions,
            dir.path(),
            &HashMap::new(),
            &mut models,
            dir.path(),
            now + 1000,
        );
        assert_eq!(sessions[0].session, id);
        assert!(sessions[0].busy);
        assert_eq!(sessions[0].model, "example-model");
        assert!(sessions[0].activity_at > 0);
    }

    // Headless Codex exec adopts rollout with >4KiB header using cwd + launch timestamp
    #[test]
    fn codex_exec_resolves_large_header_rollout_by_cwd_and_start() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("codex");
        let rdir = base.join("sessions/2026/10/15");
        std::fs::create_dir_all(&rdir).unwrap();
        let id = "aaaaaaaa-1234-cccc-dddd-eeeeeeeeeeee";
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
        let iso = chrono::DateTime::from_timestamp_millis(now).unwrap().to_rfc3339();
        let rpath = rdir.join(format!("rollout-2026-10-15T00-00-00-{id}.jsonl"));
        std::fs::write(
            &rpath,
            serde_json::json!({
                "timestamp": iso,
                "type": "session_meta",
                "payload": {
                    "cwd": "/tmp/recon_codex",
                    "instructions": "x".repeat(5000)
                }
            })
            .to_string()
                + "\n",
        )
        .unwrap();

        let (_, rollouts) = codex_session_directories(&base, dir.path());
        assert!(rollouts.contains_key(id));

        let mut sessions = vec![AiSession {
            provider: "codex".into(),
            cwd: "/tmp/recon_codex".into(),
            started_at: now,
            headless: true,
            model: "example-model".into(),
            resources: Some(SessionResources::default()),
            ..Default::default()
        }];
        let mut models = HashMap::new();
        attach_headless_activity_with(
            &mut sessions,
            dir.path(),
            &rollouts,
            &mut models,
            dir.path(),
            now + Duration::from_secs(1).as_millis() as i64,
        );
        assert_eq!(sessions[0].session, id);
        assert!(sessions[0].busy);
        assert_eq!(sessions[0].model, "example-model");
    }

    // K2: heavyGpuHolders
    #[test]
    fn heavy_gpu_holders_matches_ts_rules() {
        let now = 1_788_500_000.0;
        let records = vec![
            serde_json::json!({"id": "r31-1", "lane": "/q/recon_r31_gpu", "gpu": "laptop:1", "state": "running", "heartbeat": now - 30.0}),
            serde_json::json!({"id": "stale-2", "lane": "/q/recon_old", "gpu": "laptop:0", "state": "running", "heartbeat": now - 500.0}),
            serde_json::json!({"id": "recon_z-up-4", "lane": "/q/recon_z", "gpu": "upstairs:0", "state": "detached", "heartbeat": now - 9999.0}),
        ];
        let alive = vec!["job-heavy-recon_z-up-4".to_owned()];
        let h = heavy_gpu_holders(&records, now, Some(&alive));
        assert_eq!(h.get("laptop:1"), Some(&vec!["r31_gpu".to_owned()]));
        assert_eq!(h.get("upstairs:0"), Some(&vec!["z".to_owned()]));
        assert!(!h.contains_key("laptop:0"));
    }

    #[test]
    fn ambiguous_cwd_or_rollouts_refuse_adoption_and_cached_model_survives() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
        let id1 = "11111111-1111-1111-1111-111111111111";
        let id2 = "22222222-2222-2222-2222-222222222222";
        let p1 = dir.path().join("r1.jsonl");
        std::fs::write(&p1, "{\"type\":\"tool_result\",\"output\":\"no model here\"}\n").unwrap();

        let mut rollouts = HashMap::new();
        rollouts.insert(id1.to_owned(), CodexRollout { path: p1.clone(), cwd: "/tmp/shared".into(), started_at: now });
        rollouts.insert(id2.to_owned(), CodexRollout { path: p1.clone(), cwd: "/tmp/shared".into(), started_at: now + 1000 });

        // Two matching rollouts for one session -> refuse to guess
        let mut sessions = vec![AiSession {
            provider: "codex".into(),
            cwd: "/tmp/shared".into(),
            started_at: now,
            headless: true,
            ..Default::default()
        }];
        let mut cache = HashMap::new();
        attach_headless_activity_with(&mut sessions, dir.path(), &rollouts, &mut cache, dir.path(), now + 2000);
        assert!(sessions[0].session.is_empty());

        // Cached model survives a tool-only transcript tail when session id is known
        let mut known = vec![AiSession {
            provider: "codex".into(),
            cwd: "/tmp/shared".into(),
            started_at: now,
            session: id1.into(),
            session_ids: vec![id1.into()],
            headless: true,
            ..Default::default()
        }];
        cache.insert(id1.into(), "gpt-6-codex".into());
        attach_headless_activity_with(&mut known, dir.path(), &rollouts, &mut cache, dir.path(), now + 2000);
        assert_eq!(known[0].model, "gpt-6-codex");
    }

    // P1-8: file modified after tick-start `ctx.now` still marks headless lane busy
    #[test]
    fn attach_headless_activity_uses_fresh_now_for_mid_tick_writes() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = "/tmp/recon_mid_tick_lane";
        let id = "cccccccc-1111-2222-3333-444444444444";
        let slug = claude_project_slug(cwd);
        let pdir = dir.path().join(".claude/projects").join(&slug);
        std::fs::create_dir_all(&pdir).unwrap();
        let real_now = infomarchy_core::now_ms();
        // Tick started 2 seconds BEFORE the file was written
        let tick_start = real_now - 2_000;
        let iso = chrono::DateTime::from_timestamp_millis(real_now).unwrap().to_rfc3339();
        std::fs::write(
            pdir.join(format!("{id}.jsonl")),
            serde_json::json!({"timestamp": iso, "message": {"model": "claude-opus-5-6"}}).to_string()
                + "\n",
        )
        .unwrap();

        let ctx = CollectContext::for_home(dir.path().to_path_buf(), tick_start);
        let mut sessions = vec![AiSession {
            provider: "claude".into(),
            cwd: cwd.into(),
            started_at: tick_start,
            session: id.into(),
            session_ids: vec![id.into()],
            headless: true,
            resources: Some(SessionResources::default()),
            ..Default::default()
        }];
        attach_headless_activity(&ctx, &mut sessions);
        assert!(sessions[0].activity_at >= tick_start);
        assert!(sessions[0].busy, "headless lane written mid-tick must remain busy");
    }
}
