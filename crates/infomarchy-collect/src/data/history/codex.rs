//! `codex` history reader (`codexHistory()`, `codexSessionDirectories()`,
//! `rolloutSessionId()`, `rolloutCwd()` in `collector.ts`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use infomarchy_core::providers::{CodexThread, ProviderHistory};
use infomarchy_core::redact::{home_relative, safe_prompt, ui_string};
use infomarchy_core::RecentTask;
use regex::Regex;

use crate::context::CollectContext;
use crate::data::heatmap;

use super::{
    bump_and_count, clean_session_id, file_sig, json_f64, ls_names, parse_iso_ms,
    parse_json_bounded_depth, read_history_tail, read_regular_file_head,
    read_regular_file_limited, use_process_env, CachedCodexHist, CachedCodexIndex,
    CachedCodexRollout, CachedRawRow, HistoryOutput, HistoryState, MAX_COLLECTION_ITEMS,
    MAX_FILE_BYTES,
};

/// Metadata from the first 4 KiB of a Codex rollout JSONL file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexRollout {
    pub path: PathBuf,
    /// Home-relative (`~/...`) cwd from the `session_meta` header.
    pub cwd: String,
    /// Launch timestamp (epoch ms) from the header, or 0.
    pub started_at: i64,
}

static ROLLOUT_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)rollout-.*?-([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\.jsonl$")
        .expect("static regex")
});

static ROLLOUT_CWD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""cwd"\s*:\s*"((?:[^"\\]|\\.){0,4096})""#).expect("static regex")
});

static ROLLOUT_TS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*\{\s*"timestamp"\s*:\s*"([^"]+)""#).expect("static regex")
});

pub fn codex_base_dir(ctx: &CollectContext) -> PathBuf {
    if use_process_env(ctx)
        && let Ok(dir) = std::env::var("CODEX_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    ctx.home.join(".codex")
}

/// Extract UUID session id from `rollout-...-<uuid>.jsonl`.
pub fn rollout_session_id(file_name: &str) -> String {
    ROLLOUT_ID_RE
        .captures(file_name)
        .and_then(|c| c.get(1))
        .map(|m| clean_session_id(m.as_str()))
        .unwrap_or_default()
}

/// Extract `cwd` from the first line of a rollout header (even when the line
/// exceeds 4 KiB and is truncated mid-JSON).
pub fn rollout_cwd(head: &str) -> String {
    let line = head.split('\n').next().unwrap_or("");
    let Some(caps) = ROLLOUT_CWD_RE.captures(line) else {
        return String::new();
    };
    let raw = caps.get(1).map(|m| m.as_str()).unwrap_or("");
    serde_json::from_str::<String>(&format!("\"{raw}\"")).unwrap_or_default()
}

/// Walk `base/sessions/YYYY/MM/DD/*.jsonl` (newest first, capped at 256 files)
/// reading only the first 4 KiB of each file to extract `cwd` and `startedAt`.
pub fn codex_session_directories(
    base: &Path,
    home: &Path,
) -> (HashMap<String, String>, HashMap<String, CodexRollout>) {
    let mut cache = HashMap::new();
    codex_session_directories_cached(base, home, &mut cache)
}

fn codex_session_directories_cached(
    base: &Path,
    home: &Path,
    cache: &mut HashMap<PathBuf, CachedCodexRollout>,
) -> (HashMap<String, String>, HashMap<String, CodexRollout>) {
    let mut dirs = HashMap::new();
    let mut rollouts = HashMap::new();
    let root = base.join("sessions");
    let mut files = Vec::new();

    let mut years = ls_names(&root);
    years.sort();
    years.reverse();

    'outer: for year in years.into_iter().take(4) {
        let y_dir = root.join(&year);
        let mut months = ls_names(&y_dir);
        months.sort();
        months.reverse();
        for month in months.into_iter().take(12) {
            let m_dir = y_dir.join(&month);
            let mut days = ls_names(&m_dir);
            days.sort();
            days.reverse();
            for day in days.into_iter().take(31) {
                let d_dir = m_dir.join(&day);
                let mut names: Vec<String> = ls_names(&d_dir)
                    .into_iter()
                    .filter(|f| f.ends_with(".jsonl"))
                    .collect();
                names.sort();
                names.reverse();
                for file in names.into_iter().take(MAX_COLLECTION_ITEMS) {
                    files.push(d_dir.join(file));
                    if files.len() >= MAX_COLLECTION_ITEMS {
                        break 'outer;
                    }
                }
            }
        }
    }

    let home_str = home.to_string_lossy();
    let mut live_paths = HashSet::with_capacity(files.len());
    for path in files.into_iter().take(MAX_COLLECTION_ITEMS) {
        live_paths.insert(path.clone());
        let Some(sig) = file_sig(&path) else {
            continue;
        };
        let entry = if let Some(hit) = cache.get(&path)
            && hit.sig == sig
        {
            hit.rollout.clone()
        } else {
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let id = rollout_session_id(fname);
            if id.is_empty() || sig.len == 0 {
                cache.insert(path, CachedCodexRollout { sig, rollout: None });
                None
            } else if let Some(head) = read_regular_file_head(&path, 4096) {
                let cwd = rollout_cwd(&head);
                let parsed = if cwd.is_empty() {
                    None
                } else {
                    let short = home_relative(&cwd, &home_str);
                    let started_at = ROLLOUT_TS_RE
                        .captures(&head)
                        .and_then(|c| c.get(1))
                        .and_then(|m| parse_iso_ms(m.as_str()))
                        .unwrap_or(0);
                    Some((id, CodexRollout { path: path.clone(), cwd: short, started_at }))
                };
                cache.insert(path, CachedCodexRollout { sig, rollout: parsed.clone() });
                parsed
            } else {
                // Read failed (permission/transient I/O): keep prior cached rollout
                // with its old sig so the next tick retries.
                cache.get(&path).and_then(|hit| hit.rollout.clone())
            }
        };
        if let Some((id, rollout)) = entry
            && !dirs.contains_key(&id)
        {
            dirs.insert(id.clone(), rollout.cwd.clone());
            rollouts.insert(id, rollout);
        }
    }
    cache.retain(|k, _| live_paths.contains(k));

    (dirs, rollouts)
}

fn parse_codex_history_file(path: &Path) -> Option<(u64, Vec<CachedRawRow>)> {
    let hist = read_history_tail(path, MAX_FILE_BYTES)?;
    let mut prompts = 0_u64;
    let mut entries = Vec::new();
    for line in hist.split('\n').filter(|l| !l.is_empty()) {
        let Some(e) = parse_json_bounded_depth(line, 2048, 12) else {
            continue;
        };
        let ts_sec = json_f64(e.get("ts")).unwrap_or(0.0);
        let ts = (ts_sec * 1000.0) as i64;
        if ts <= 0 {
            continue;
        }
        prompts += 1;
        let raw_sid = e.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
        let text = e.get("text").and_then(|v| v.as_str()).unwrap_or("");
        entries.push(CachedRawRow { ts, session: raw_sid.to_owned(), text: safe_prompt(text) });
    }
    Some((prompts, entries))
}

fn parse_codex_index_file(path: &Path) -> Option<(Vec<CodexThread>, u64)> {
    let index_txt = read_regular_file_limited(path, MAX_FILE_BYTES, 75)?;
    let mut threads = Vec::new();
    for line in index_txt.split('\n').filter(|l| !l.is_empty()) {
        let Some(e) = parse_json_bounded_depth(line, 2048, 12) else {
            continue;
        };
        let updated_raw = e.get("updated_at").and_then(|v| v.as_str()).unwrap_or("");
        let Some(updated_at) = parse_iso_ms(&ui_string(updated_raw, 64)) else {
            continue;
        };
        let id = clean_session_id(e.get("id").and_then(|v| v.as_str()).unwrap_or(""));
        let name = ui_string(e.get("thread_name").and_then(|v| v.as_str()).unwrap_or(""), 120);
        threads.push(CodexThread { id, name, updated_at });
    }
    threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
    let thread_count = threads.len() as u64;
    threads.truncate(8);
    Some((threads, thread_count))
}

/// Read Codex history, rollouts, and session index from `base` (uncached).
pub fn read_from(base: &Path, ctx: &CollectContext, out: &mut HistoryOutput) {
    let mut temp_state = HistoryState::default();
    read_from_cached(base, ctx, &mut temp_state, out);
}

fn read_from_cached(
    base: &Path,
    ctx: &CollectContext,
    state: &mut HistoryState,
    out: &mut HistoryOutput,
) {
    if !base.exists() {
        out.providers.codex = ProviderHistory { present: false, ..Default::default() };
        return;
    }

    let (directories, rollouts) =
        codex_session_directories_cached(base, &ctx.home, &mut state.codex_rollouts);
    out.codex_rollouts = rollouts;

    let hist_path = base.join("history.jsonl");
    let (prompts, hist_entries) = match file_sig(&hist_path) {
        Some(sig) => {
            let hit = state
                .codex_hist
                .as_ref()
                .filter(|c| c.path == hist_path && c.sig == sig);
            if let Some(c) = hit {
                (c.prompts, c.rows.clone())
            } else if let Some((p, rows)) = parse_codex_history_file(&hist_path) {
                state.codex_hist =
                    Some(CachedCodexHist { path: hist_path, sig, prompts: p, rows: rows.clone() });
                (p, rows)
            } else if let Some(prev) = state.codex_hist.as_ref().filter(|c| c.path == hist_path) {
                (prev.prompts, prev.rows.clone())
            } else {
                (0, Vec::new())
            }
        }
        None => {
            state.codex_hist = None;
            (0, Vec::new())
        }
    };

    for row in hist_entries {
        bump_and_count(out, ctx.now, "codex", row.ts);
        if heatmap::plausible_timestamp(row.ts, ctx.now) {
            let clean_sid = clean_session_id(&row.session);
            let project = directories.get(&clean_sid).cloned().unwrap_or_default();
            out.recent.push(RecentTask {
                provider: "codex".into(),
                ts: row.ts,
                project,
                text: row.text,
                session: row.session,
                activity_cell: -1,
                live: false,
                window: None,
                pid: None,
            });
        }
    }

    let idx_path = base.join("session_index.jsonl");
    let (threads, thread_count) = match file_sig(&idx_path) {
        Some(sig) => {
            let hit = state
                .codex_index
                .as_ref()
                .filter(|c| c.path == idx_path && c.sig == sig);
            if let Some(c) = hit {
                (c.threads.clone(), c.thread_count)
            } else if let Some((threads, thread_count)) = parse_codex_index_file(&idx_path) {
                state.codex_index = Some(CachedCodexIndex {
                    path: idx_path,
                    sig,
                    threads: threads.clone(),
                    thread_count,
                });
                (threads, thread_count)
            } else if let Some(prev) = state.codex_index.as_ref().filter(|c| c.path == idx_path) {
                (prev.threads.clone(), prev.thread_count)
            } else {
                (Vec::new(), 0)
            }
        }
        None => {
            state.codex_index = None;
            (Vec::new(), 0)
        }
    };

    out.providers.codex = ProviderHistory {
        present: true,
        prompts: Some(prompts),
        threads: Some(threads),
        thread_count: Some(thread_count),
        ..Default::default()
    };
}

/// Read new history for this tick (cached by `(mtime, len, ino)` in `state`).
pub fn read(ctx: &CollectContext, state: &mut HistoryState, out: &mut HistoryOutput) {
    read_from_cached(&codex_base_dir(ctx), ctx, state, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    // D15, D16, D17
    #[test]
    fn rollout_id_and_cwd_parsing_including_large_headers() {
        let id = "aaaaaaaa-1234-cccc-dddd-eeeeeeeeeeee";
        assert_eq!(rollout_session_id(&format!("rollout-2026-08-30T17-03-16-{id}.jsonl")), id);
        assert_eq!(rollout_session_id("history.jsonl"), "");

        // Only first line counts; later lines ignored
        let head = "{\"payload\":{\"cwd\":\"/tmp/a b\"}}\n{\"cwd\":\"/wrong\"}\n";
        assert_eq!(rollout_cwd(head), "/tmp/a b");
        assert_eq!(rollout_cwd("not json"), "");

        // 512 KiB rollout with >4 KiB first line still resolves cwd from 4 KiB head
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(format!("rollout-2026-10-15T00-00-00-{id}.jsonl"));
        let big = serde_json::json!({
            "timestamp": "2026-10-15T00:00:00Z",
            "type": "session_meta",
            "payload": {
                "cwd": "/home/dev/Work",
                "instructions": "x".repeat(512 * 1024)
            }
        })
        .to_string()
            + "\n";
        std::fs::write(&p, &big).unwrap();
        let head = read_regular_file_head(&p, 4096).unwrap();
        assert_eq!(head.len(), 4096);
        assert_eq!(rollout_cwd(&head), "/home/dev/Work");
    }

    #[test]
    fn codex_history_resolves_project_and_threads() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let base = dir.path().join(".codex");
        let sess_dir = base.join("sessions/2026/10/15");
        std::fs::create_dir_all(&sess_dir).unwrap();
        let id = "11111111-2222-3333-4444-555555555555";
        let work = dir.path().join("Code/atlas");
        std::fs::write(
            sess_dir.join(format!("rollout-2026-10-15T00-00-00-{id}.jsonl")),
            format!(
                "{{\"timestamp\":\"2026-10-15T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"cwd\":\"{}\"}}}}\n",
                work.display()
            ),
        )
        .unwrap();
        std::fs::write(
            base.join("history.jsonl"),
            serde_json::json!({
                "ts": (now - 10_000) / 1000,
                "text": "fix the parser",
                "session_id": id
            })
            .to_string()
                + "\n",
        )
        .unwrap();
        std::fs::write(
            base.join("session_index.jsonl"),
            serde_json::json!({
                "id": id,
                "thread_name": "Parser fix",
                "updated_at": "2026-10-15T01:00:00Z"
            })
            .to_string()
                + "\n",
        )
        .unwrap();

        let mut state = HistoryState::default();
        let out = super::super::collect_history(&ctx, &mut state);
        assert!(out.providers.codex.present);
        assert_eq!(out.providers.codex.prompts, Some(1));
        assert_eq!(out.providers.codex.thread_count, Some(1));
        assert_eq!(out.recent.len(), 1);
        assert_eq!(out.recent[0].project, "~/Code/atlas");
        assert!(out.codex_rollouts.contains_key(id));
    }

    // Round 2 P1: unreadable rollout / history / index files must not be cached as empty.
    #[test]
    fn codex_unreadable_files_are_not_cached_and_recover_when_readable() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let base = dir.path().join(".codex");
        let sess_dir = base.join("sessions/2026/10/15");
        std::fs::create_dir_all(&sess_dir).unwrap();
        let id = "11111111-2222-3333-4444-555555555555";
        let work = dir.path().join("Code/atlas");
        let rollout_path = sess_dir.join(format!("rollout-2026-10-15T00-00-00-{id}.jsonl"));
        let hist_path = base.join("history.jsonl");
        let idx_path = base.join("session_index.jsonl");

        std::fs::write(
            &rollout_path,
            format!(
                "{{\"timestamp\":\"2026-10-15T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"cwd\":\"{}\"}}}}\n",
                work.display()
            ),
        )
        .unwrap();
        std::fs::write(
            &hist_path,
            serde_json::json!({"ts": (now - 10_000) / 1000, "text": "recover me", "session_id": id})
                .to_string()
                + "\n",
        )
        .unwrap();
        std::fs::write(
            &idx_path,
            serde_json::json!({"id": id, "thread_name": "Recovered thread", "updated_at": "2026-10-15T01:00:00Z"})
                .to_string()
                + "\n",
        )
        .unwrap();

        for p in [&rollout_path, &hist_path, &idx_path] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o000)).unwrap();
        }

        let mut state = HistoryState::default();
        let blocked = super::super::collect_history(&ctx, &mut state);
        assert_eq!(blocked.providers.codex.prompts, Some(0));
        assert_eq!(blocked.providers.codex.thread_count, Some(0));
        assert!(blocked.codex_rollouts.is_empty());
        assert!(state.codex_hist.is_none());
        assert!(state.codex_index.is_none());
        assert!(state.codex_rollouts.is_empty());

        for p in [&rollout_path, &hist_path, &idx_path] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        // File content/mtime unchanged; next tick must read and cache real data.
        let recovered = super::super::collect_history(&ctx, &mut state);
        assert_eq!(recovered.providers.codex.prompts, Some(1));
        assert_eq!(recovered.providers.codex.thread_count, Some(1));
        assert_eq!(recovered.recent.len(), 1);
        assert_eq!(recovered.recent[0].text, "recover me");
        assert_eq!(recovered.recent[0].project, "~/Code/atlas");
        assert!(recovered.codex_rollouts.contains_key(id));
    }
}
