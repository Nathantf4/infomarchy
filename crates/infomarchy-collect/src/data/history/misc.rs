//! `misc` history readers: Pi (`piHistory`), Kimi (`kimiHistory`), and Cursor
//! (`cursorHistory`, `cursorProjectPath`, `cursorWorkspaceDir`, `cursorUserText`,
//! `cursorTimestamp`, `cursorTranscriptBusy`, `cursorCurrentChat`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{NaiveDate, TimeZone, Utc};
use infomarchy_core::providers::ProviderHistory;
use infomarchy_core::redact::{safe_prompt, ui_string};
use infomarchy_core::RecentTask;
use regex::Regex;

use crate::context::CollectContext;
use crate::data::heatmap;

use super::{
    bump_and_count, clean_session_id, file_mtime_ms, file_sig, is_real_dir, json_f64, ls_names,
    parse_iso_ms, parse_json_bounded_depth, read_history_tail, read_regular_file_head,
    read_regular_file_limited, use_process_env, CachedCursorFile, CachedKimiFile, CachedPiFile,
    FileSig, HistoryOutput, HistoryState, MAX_COLLECTION_ITEMS, MAX_FILE_BYTES,
};

static PI_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"_([0-9A-Za-z][0-9A-Za-z_-]{7,127})\.jsonl$").expect("static regex")
});

static USER_QUERY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<user_query>(.*?)</user_query>").expect("static regex"));

static TIMESTAMP_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<timestamp>.*?</timestamp>").expect("static regex"));

static CURSOR_TS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)<timestamp>[^<]*?([A-Za-z]{3})[a-z]*\s+(\d{1,2}),\s*(\d{4}),\s*(\d{1,2}):(\d{2})\s*(AM|PM)\s*\(UTC([+-]\d{1,2})(?::?(\d{2}))?\)",
    )
    .expect("static regex")
});

const CURSOR_MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

// ---------------------------------------------------------------------------
// Pi
// ---------------------------------------------------------------------------

/// Extract Pi text content from a message JSON object (`piUserText`).
pub fn pi_user_text(message: &serde_json::Value) -> String {
    let Some(content) = message.get("content") else {
        return String::new();
    };
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    let Some(arr) = content.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in arr {
        if let Some(obj) = block.as_object()
            && obj.get("type").and_then(|v| v.as_str()) == Some("text")
            && let Some(t) = obj.get("text").and_then(|v| v.as_str())
        {
            parts.push(t);
        }
    }
    parts.join(" ")
}

/// Extract session id from Pi filename `<ts>_<id>.jsonl` (`piSessionIdFromName`).
pub fn pi_session_id_from_name(file_name: &str) -> String {
    PI_NAME_RE
        .captures(file_name)
        .and_then(|c| c.get(1))
        .map(|m| clean_session_id(m.as_str()))
        .unwrap_or_default()
}

fn parse_pi_file(full: &Path, name: &str, sig: FileSig) -> Option<CachedPiFile> {
    let mut cwd = String::new();
    let mut session = pi_session_id_from_name(name);
    if sig.len > 0 {
        let head = read_regular_file_head(full, 4096)?;
        let first_line = head.split('\n').next().unwrap_or("");
        if let Some(header) = parse_json_bounded_depth(first_line, 2048, 8)
            && header.get("type").and_then(|v| v.as_str()) == Some("session")
        {
            if let Some(c) = header.get("cwd").and_then(|v| v.as_str()) {
                cwd = c.to_owned();
            }
            if let Some(id_raw) = header.get("id").and_then(|v| v.as_str()) {
                let id = clean_session_id(id_raw);
                if !id.is_empty() {
                    session = id;
                }
            }
        }
    }

    let text = read_history_tail(full, MAX_FILE_BYTES)?;
    let mut rows = Vec::new();
    for line in text.split('\n').filter(|l| !l.is_empty()) {
        let Some(entry) = parse_json_bounded_depth(line, 4096, 12) else {
            continue;
        };
        if entry.get("type").and_then(|v| v.as_str()) != Some("message") {
            continue;
        }
        let message = entry
            .get("message")
            .filter(|v| v.is_object())
            .unwrap_or(&entry);
        if message.get("role").and_then(|v| v.as_str()) != Some("user") {
            continue;
        }
        let raw = pi_user_text(message);
        if raw.is_empty() {
            continue;
        }
        let ts = json_f64(message.get("timestamp"))
            .filter(|&n| n > 0.0)
            .map(|n| n as i64)
            .or_else(|| {
                entry
                    .get("timestamp")
                    .and_then(|v| v.as_str())
                    .and_then(parse_iso_ms)
            });
        if let Some(ts) = ts {
            rows.push((ts, safe_prompt(&raw)));
        }
    }
    Some(CachedPiFile { sig, cwd, session, rows })
}

pub fn read_pi_from(root: &Path, ctx: &CollectContext, out: &mut HistoryOutput) {
    let mut temp_state = HistoryState::default();
    read_pi_cached(root, ctx, &mut temp_state, out);
}

fn read_pi_cached(
    root: &Path,
    ctx: &CollectContext,
    state: &mut HistoryState,
    out: &mut HistoryOutput,
) {
    if !root.exists() {
        state.pi_files.clear();
        out.providers.pi = ProviderHistory { present: false, ..Default::default() };
        return;
    }

    let mut prompts = 0_u64;
    let mut session_ids = HashSet::new();
    let mut files_seen = 0_usize;
    let mut live_files = HashSet::new();

    for group in ls_names(root).into_iter().take(MAX_COLLECTION_ITEMS) {
        let group_path = root.join(&group);
        if !is_real_dir(&group_path) {
            continue;
        }
        let mut names: Vec<String> = ls_names(&group_path)
            .into_iter()
            .filter(|n| n.ends_with(".jsonl"))
            .collect();
        names.sort();
        names.reverse();

        for name in names.into_iter().take(MAX_COLLECTION_ITEMS) {
            if files_seen >= MAX_COLLECTION_ITEMS {
                break;
            }
            let full = group_path.join(&name);
            let Some(sig) = file_sig(&full) else {
                continue;
            };
            files_seen += 1;
            live_files.insert(full.clone());

            let parsed = if let Some(hit) = state.pi_files.get(&full)
                && hit.sig == sig
            {
                Some(hit.clone())
            } else if let Some(c) = parse_pi_file(&full, &name, sig) {
                state.pi_files.insert(full, c.clone());
                Some(c)
            } else {
                // On transient read failure, preserve prior cached entry (old sig) to retry next tick.
                state.pi_files.get(&full).cloned()
            };

            let Some(cached) = parsed else {
                continue;
            };
            let project = ctx.tilde(&cached.cwd);
            let session = cached.session;
            for (ts, text) in cached.rows {
                prompts += 1;
                if !session.is_empty() {
                    session_ids.insert(session.clone());
                }
                bump_and_count(out, ctx.now, "pi", ts);
                if heatmap::plausible_timestamp(ts, ctx.now) {
                    out.recent.push(RecentTask {
                        provider: "pi".into(),
                        ts,
                        project: project.clone(),
                        text,
                        session: session.clone(),
                        activity_cell: -1,
                        live: false,
                        window: None,
                        pid: None,
                    });
                }
            }
        }
        if files_seen >= MAX_COLLECTION_ITEMS {
            break;
        }
    }
    state.pi_files.retain(|k, _| live_files.contains(k));

    out.providers.pi = ProviderHistory {
        present: true,
        prompts: Some(prompts),
        sessions: Some(session_ids.len() as u64),
        ..Default::default()
    };
}

// ---------------------------------------------------------------------------
// Kimi Code
// ---------------------------------------------------------------------------

fn parse_kimi_wire(wire: &Path) -> Option<Vec<(i64, Option<String>)>> {
    let txt = read_history_tail(wire, MAX_FILE_BYTES)?;
    let mut rows = Vec::new();
    for line in txt.split('\n').filter(|l| !l.is_empty()) {
        if !line.contains("\"context.append_message\"") || !line.contains("\"role\":\"user\"") {
            continue;
        }
        let Some(e) = parse_json_bounded_depth(line, 8192, 12) else {
            continue;
        };
        let Some(ts_f) = json_f64(e.get("time")).filter(|&n| n > 0.0) else {
            continue;
        };
        let ts = ts_f as i64;
        let raw_text = e
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|p| p.get("type").and_then(|v| v.as_str()) == Some("text"))
                    .and_then(|p| p.get("text").and_then(|v| v.as_str()))
            })
            .unwrap_or("");
        let cleaned = ui_string(raw_text, 4096);
        let trimmed = cleaned.trim();
        let kept = if trimmed.is_empty() || trimmed.starts_with('<') || trimmed.starts_with('/') {
            None
        } else {
            Some(safe_prompt(trimmed))
        };
        rows.push((ts, kept));
    }
    Some(rows)
}

pub fn read_kimi_from(base: &Path, ctx: &CollectContext, out: &mut HistoryOutput) {
    let mut temp_state = HistoryState::default();
    read_kimi_cached(base, ctx, &mut temp_state, out);
}

fn read_kimi_cached(
    base: &Path,
    ctx: &CollectContext,
    state: &mut HistoryState,
    out: &mut HistoryOutput,
) {
    if !base.exists() {
        state.kimi_files.clear();
        out.providers.kimi = ProviderHistory { present: false, ..Default::default() };
        return;
    }

    let mut work_dir_by_session = HashMap::new();
    if let Some(index_txt) =
        read_regular_file_limited(&base.join("session_index.jsonl"), MAX_FILE_BYTES, 75)
    {
        let lines: Vec<&str> = index_txt.split('\n').filter(|l| !l.is_empty()).collect();
        let start = lines.len().saturating_sub(MAX_COLLECTION_ITEMS);
        for line in &lines[start..] {
            let Some(e) = parse_json_bounded_depth(line, 2048, 12) else {
                continue;
            };
            let id = clean_session_id(e.get("sessionId").and_then(|v| v.as_str()).unwrap_or(""));
            let dir = ui_string(e.get("workDir").and_then(|v| v.as_str()).unwrap_or(""), 512);
            if !id.is_empty() && !dir.is_empty() {
                work_dir_by_session.insert(id, ctx.tilde(&dir));
            }
        }
    }

    let mut prompts = 0_u64;
    let mut live_files = HashSet::new();
    let sessions_root = base.join("sessions");
    'outer: for wd in ls_names(&sessions_root).into_iter().take(MAX_COLLECTION_ITEMS) {
        let wd_full = sessions_root.join(&wd);
        if !is_real_dir(&wd_full) {
            continue;
        }
        for sid in ls_names(&wd_full).into_iter().take(MAX_COLLECTION_ITEMS) {
            let wire = wd_full.join(&sid).join("agents/main/wire.jsonl");
            let Some(sig) = file_sig(&wire) else {
                continue;
            };
            live_files.insert(wire.clone());
            let session = clean_session_id(&sid);
            let rows = if let Some(hit) = state.kimi_files.get(&wire)
                && hit.sig == sig
            {
                hit.rows.clone()
            } else if let Some(parsed) = parse_kimi_wire(&wire) {
                state
                    .kimi_files
                    .insert(wire, CachedKimiFile { sig, rows: parsed.clone() });
                parsed
            } else if let Some(prev) = state.kimi_files.get(&wire) {
                prev.rows.clone()
            } else {
                Vec::new()
            };
            for (ts, maybe_text) in rows {
                prompts += 1;
                bump_and_count(out, ctx.now, "kimi", ts);
                if !heatmap::plausible_timestamp(ts, ctx.now) {
                    continue;
                }
                if let Some(text) = maybe_text {
                    let project = work_dir_by_session.get(&session).cloned().unwrap_or_default();
                    out.recent.push(RecentTask {
                        provider: "kimi".into(),
                        ts,
                        project,
                        text,
                        session: session.clone(),
                        activity_cell: -1,
                        live: false,
                        window: None,
                        pid: None,
                    });
                }
            }
            if prompts >= MAX_COLLECTION_ITEMS as u64 {
                break 'outer;
            }
        }
    }
    state.kimi_files.retain(|k, _| live_files.contains(k));

    out.providers.kimi = ProviderHistory {
        present: true,
        prompts: Some(prompts),
        ..Default::default()
    };
}

// ---------------------------------------------------------------------------
// Cursor
// ---------------------------------------------------------------------------

pub fn cursor_base_dir(ctx: &CollectContext) -> PathBuf {
    if use_process_env(ctx)
        && let Ok(dir) = std::env::var("CURSOR_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    ctx.home.join(".cursor")
}

/// Resolve Cursor's ambiguous dashed directory name (`home-u-repos-four-monorepo`)
/// against the filesystem (`cursorProjectPath`).
pub fn cursor_project_path<F>(dir: &str, mut exists: F) -> String
where
    F: FnMut(&str) -> bool,
{
    if dir.is_empty() || dir == "empty-window" || dir.starts_with('.') {
        return String::new();
    }
    let parts: Vec<&str> = dir.split('-').collect();
    if parts.len() > 64 {
        return String::new();
    }
    let mut path = String::new();
    let mut i = 0;
    while i < parts.len() {
        let mut segment = parts[i].to_owned();
        let mut next = i + 1;
        while !exists(&format!("{path}/{segment}")) && next < parts.len() {
            segment.push('-');
            segment.push_str(parts[next]);
            next += 1;
        }
        let candidate = format!("{path}/{segment}");
        if !exists(&candidate) {
            return String::new();
        }
        path = candidate;
        i = next;
    }
    path
}

/// Reverse of [`cursor_project_path`]: `/home/u/repos/app/` -> `home-u-repos-app`.
pub fn cursor_workspace_dir(cwd: &str) -> String {
    if !cwd.starts_with('/') {
        return String::new();
    }
    cwd.trim_end_matches('/').trim_start_matches('/').replace('/', "-")
}

/// Unwrap `<user_query>` or strip `<timestamp>` from a Cursor user message (`cursorUserText`).
pub fn cursor_user_text(message: &serde_json::Value) -> String {
    let Some(content) = message.get("content") else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(s) = content.as_str() {
        parts.push(s);
    } else if let Some(arr) = content.as_array() {
        for block in arr {
            if let Some(obj) = block.as_object()
                && obj.get("type").and_then(|v| v.as_str()) == Some("text")
                && let Some(t) = obj.get("text").and_then(|v| v.as_str())
            {
                parts.push(t);
            }
        }
    }
    let joined = parts.join(" ");
    if let Some(caps) = USER_QUERY_RE.captures(&joined) {
        caps.get(1).map(|m| m.as_str().trim().to_owned()).unwrap_or_default()
    } else {
        TIMESTAMP_TAG_RE.replace_all(&joined, " ").trim().to_owned()
    }
}

/// Parse `<timestamp>Weekday, Mon D, YYYY, h:mm AM|PM (UTC±H[:MM])</timestamp>`
/// into epoch ms, or `0` if invalid or implausible (`cursorTimestamp`).
pub fn cursor_timestamp(text: &str, now: i64) -> i64 {
    let Some(caps) = CURSOR_TS_RE.captures(text) else {
        return 0;
    };
    let mon_str = caps[1].to_ascii_lowercase();
    let Some(month_idx) = CURSOR_MONTHS.iter().position(|&m| m == mon_str) else {
        return 0;
    };
    let Ok(day) = caps[2].parse::<u32>() else { return 0 };
    let Ok(year) = caps[3].parse::<i32>() else { return 0 };
    let Ok(raw_hour) = caps[4].parse::<u32>() else { return 0 };
    let Ok(minute) = caps[5].parse::<u32>() else { return 0 };
    if minute >= 60 {
        return 0;
    }
    let mut hour = raw_hour % 12;
    if caps[6].eq_ignore_ascii_case("PM") {
        hour += 12;
    }
    let tz_hr_str = &caps[7];
    let sign: i64 = if tz_hr_str.starts_with('-') { -1 } else { 1 };
    let Ok(tz_h) = tz_hr_str.trim_start_matches(['+', '-']).parse::<i64>() else {
        return 0;
    };
    let tz_m = caps
        .get(8)
        .and_then(|m| m.as_str().parse::<i64>().ok())
        .unwrap_or(0);
    let offset_min = sign * (tz_h * 60 + tz_m);

    let Some(date) = NaiveDate::from_ymd_opt(year, (month_idx + 1) as u32, day) else {
        return 0;
    };
    let Some(ndt) = date.and_hms_opt(hour, minute, 0) else {
        return 0;
    };
    let ms = Utc.from_utc_datetime(&ndt).timestamp_millis() - offset_min * 60_000;
    if heatmap::plausible_timestamp(ms, now) {
        ms
    } else {
        0
    }
}

/// True iff the Cursor transcript ends in an assistant turn without `turn_ended`.
pub fn cursor_transcript_busy(text: &str) -> bool {
    for line in text.split('\n').rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(entry) = parse_json_bounded_depth(trimmed, 4096, 12) else {
            continue;
        };
        if !entry.is_object() {
            continue;
        }
        if entry.get("type").and_then(|v| v.as_str()) == Some("turn_ended") {
            return false;
        }
        if let Some(role) = entry.get("role").and_then(|v| v.as_str()) {
            return role == "assistant";
        }
    }
    false
}

/// Find the newest-mtime Cursor transcript chat for `cwd` (`cursorCurrentChat`).
pub fn cursor_current_chat_with<L, M>(
    base: &Path,
    cwd: &str,
    mut list: L,
    mut modified: M,
) -> (String, PathBuf)
where
    L: FnMut(&Path) -> Vec<String>,
    M: FnMut(&Path) -> i64,
{
    let dir = cursor_workspace_dir(cwd);
    if dir.is_empty() {
        return (String::new(), PathBuf::new());
    }
    let root = base.join("projects").join(&dir).join("agent-transcripts");
    let mut best_session = String::new();
    let mut best_path = PathBuf::new();
    let mut best_at = -1_i64;
    for chat in list(&root).into_iter().take(MAX_COLLECTION_ITEMS) {
        let session = clean_session_id(&chat);
        if session.is_empty() {
            continue;
        }
        let path = root.join(&chat).join(format!("{chat}.jsonl"));
        let at = modified(&path);
        if at > best_at {
            best_at = at;
            best_session = session;
            best_path = path;
        }
    }
    (best_session, best_path)
}

pub fn cursor_current_chat(base: &Path, cwd: &str) -> (String, PathBuf) {
    cursor_current_chat_with(base, cwd, ls_names, file_mtime_ms)
}

fn parse_cursor_file(path: &Path, now: i64) -> Option<Vec<(i64, String)>> {
    let text = read_history_tail(path, MAX_FILE_BYTES)?;
    let mtime = file_mtime_ms(path);
    let mut rows = Vec::new();
    for line in text.split('\n').filter(|l| !l.is_empty()) {
        let Some(entry) = parse_json_bounded_depth(line, 8192, 12) else {
            continue;
        };
        if entry.get("role").and_then(|v| v.as_str()) != Some("user") {
            continue;
        }
        let Some(msg) = entry.get("message") else {
            continue;
        };
        let raw = cursor_user_text(msg);
        if raw.is_empty() {
            continue;
        }
        let content_json = msg
            .get("content")
            .map(|c| c.to_string())
            .unwrap_or_default();
        let parsed_ts = cursor_timestamp(&content_json, now);
        let ts = if parsed_ts > 0 { parsed_ts } else { mtime };
        rows.push((ts, safe_prompt(&raw)));
    }
    Some(rows)
}

pub fn read_cursor_from(base: &Path, ctx: &CollectContext, out: &mut HistoryOutput) {
    let mut temp_state = HistoryState::default();
    read_cursor_cached(base, ctx, &mut temp_state, out);
}

fn read_cursor_cached(
    base: &Path,
    ctx: &CollectContext,
    state: &mut HistoryState,
    out: &mut HistoryOutput,
) {
    let root = base.join("projects");
    if !root.exists() {
        state.cursor_files.clear();
        out.providers.cursor = ProviderHistory { present: false, ..Default::default() };
        return;
    }

    let mut chats = 0_u64;
    let mut prompts = 0_u64;
    let mut live_files = HashSet::new();

    for dir in ls_names(&root).into_iter().take(MAX_COLLECTION_ITEMS) {
        let transcripts = root.join(&dir).join("agent-transcripts");
        if !transcripts.exists() {
            continue;
        }
        let resolved = cursor_project_path(&dir, |p| Path::new(p).exists());
        let project = ctx.tilde(&resolved);

        for chat in ls_names(&transcripts).into_iter().take(MAX_COLLECTION_ITEMS) {
            let session = clean_session_id(&chat);
            if session.is_empty() {
                continue;
            }
            let path = transcripts.join(&chat).join(format!("{chat}.jsonl"));
            let Some(sig) = file_sig(&path) else {
                continue;
            };
            live_files.insert(path.clone());

            let rows = if let Some(hit) = state.cursor_files.get(&path)
                && hit.sig == sig
            {
                Some(hit.rows.clone())
            } else if let Some(r) = parse_cursor_file(&path, ctx.now) {
                state
                    .cursor_files
                    .insert(path, CachedCursorFile { sig, rows: r.clone() });
                Some(r)
            } else {
                // On transient read failure, preserve prior cached entry (old sig) to retry next tick.
                state.cursor_files.get(&path).map(|hit| hit.rows.clone())
            };
            let Some(rows) = rows else {
                continue;
            };
            chats += 1;
            for (ts, text) in rows {
                if !heatmap::plausible_timestamp(ts, ctx.now) {
                    continue;
                }
                prompts += 1;
                bump_and_count(out, ctx.now, "cursor", ts);
                out.recent.push(RecentTask {
                    provider: "cursor".into(),
                    ts,
                    project: project.clone(),
                    text,
                    session: session.clone(),
                    activity_cell: -1,
                    live: false,
                    window: None,
                    pid: None,
                });
            }
        }
    }
    state.cursor_files.retain(|k, _| live_files.contains(k));

    out.providers.cursor = ProviderHistory {
        present: true,
        sessions: Some(chats),
        prompts: Some(prompts),
        ..Default::default()
    };
}

/// Read Pi, Kimi, and Cursor history for this tick (cached by `(mtime, len, ino)` in `state`).
pub fn read(ctx: &CollectContext, state: &mut HistoryState, out: &mut HistoryOutput) {
    read_pi_cached(&ctx.home.join(".pi/agent/sessions"), ctx, state, out);
    read_kimi_cached(&ctx.home.join(".kimi-code"), ctx, state, out);
    read_cursor_cached(&cursor_base_dir(ctx), ctx, state, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    // D6
    #[test]
    fn pi_helpers_and_history_e2e() {
        let uuid = "11111111-2222-3333-4444-555555555555";
        assert_eq!(pi_session_id_from_name(&format!("2026-09-07T03-41-23-789Z_{uuid}.jsonl")), uuid);
        assert_eq!(pi_user_text(&serde_json::json!({"role":"user","content":"plain"})), "plain");
        assert_eq!(
            pi_user_text(&serde_json::json!({
                "role":"user",
                "content":[{"type":"image","data":"..."},{"type":"text","text":"hello"}]
            })),
            "hello"
        );

        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let group = dir.path().join(".pi/agent/sessions/--home-tester-Work--");
        std::fs::create_dir_all(&group).unwrap();
        let work = dir.path().join("Work");
        std::fs::write(
            group.join(format!("2026-09-07T03-41-23-789Z_{uuid}.jsonl")),
            [
                serde_json::json!({"type":"session","version":3,"id":uuid,"timestamp":"2026-09-07T03:41:23Z","cwd":work.to_string_lossy()}).to_string(),
                serde_json::json!({"type":"message","id":"m1","timestamp":"2026-09-07T03:41:24Z","message":{"role":"user","content":[{"type":"text","text":"build pi"}],"timestamp":now - 5_000}}).to_string(),
                serde_json::json!({"type":"message","id":"m2","timestamp":"2026-09-07T03:41:25Z","message":{"role":"assistant","content":[{"type":"text","text":"ok"}],"timestamp":now - 4_000}}).to_string(),
            ]
            .join("\n")
                + "\n",
        )
        .unwrap();

        let mut state = HistoryState::default();
        let out = super::super::collect_history(&ctx, &mut state);
        assert_eq!(
            out.providers.pi,
            ProviderHistory { present: true, prompts: Some(1), sessions: Some(1), ..Default::default() }
        );
        assert_eq!(out.recent.len(), 1);
        assert_eq!(out.recent[0].project, "~/Work");
        assert_eq!(out.recent[0].text, "build pi");
    }

    // D7, D9, D10, D11 + cursorProjectPath / cursorWorkspaceDir / cursorCurrentChat
    #[test]
    fn cursor_helpers_and_history_e2e() {
        let tree: HashSet<&str> = [
            "/home",
            "/home/u",
            "/home/u/repos",
            "/home/u/repos/four-monorepo",
            "/home/u/repos/four-monorepo/four-os",
        ]
        .into_iter()
        .collect();
        assert_eq!(cursor_project_path("home-u-repos-four-monorepo", |p| tree.contains(p)), "/home/u/repos/four-monorepo");
        assert_eq!(cursor_project_path("home-u-repos-four-monorepo-four-os", |p| tree.contains(p)), "/home/u/repos/four-monorepo/four-os");
        assert_eq!(cursor_project_path("home-u-repos-gone", |p| tree.contains(p)), "");
        assert_eq!(cursor_project_path("empty-window", |p| tree.contains(p)), "");
        assert_eq!(cursor_project_path(".agent-data-cleanup", |p| tree.contains(p)), "");
        assert_eq!(cursor_project_path(&vec!["x"; 80].join("-"), |_| true), "");

        assert_eq!(cursor_workspace_dir("/home/u/repos/four-monorepo"), "home-u-repos-four-monorepo");
        assert_eq!(cursor_workspace_dir("/home/u/repos/app/"), "home-u-repos-app");
        assert_eq!(cursor_workspace_dir("relative/path"), "");

        // cursor_user_text (D9)
        assert_eq!(
            cursor_user_text(&serde_json::json!({
                "content": [{"type": "text", "text": "<timestamp>Wednesday, Sep 16, 2026, 3:37 PM (UTC-4)</timestamp>\n<user_query>\nload the startup context\n</user_query>"}]
            })),
            "load the startup context"
        );
        assert_eq!(cursor_user_text(&serde_json::json!({"content": "plain string"})), "plain string");
        assert_eq!(cursor_user_text(&serde_json::json!({"content": [{"type": "text", "text": "<timestamp>x</timestamp>"}]})), "");
        assert_eq!(cursor_user_text(&serde_json::json!({"content": [{"type": "tool_use", "name": "Read"}]})), "");
        assert_eq!(cursor_user_text(&serde_json::Value::Null), "");

        // cursor_timestamp (D10)
        let now = Utc.with_ymd_and_hms(2026, 12, 28, 12, 0, 0).unwrap().timestamp_millis();
        assert_eq!(
            cursor_timestamp("<timestamp>Wednesday, Sep 16, 2026, 3:37 PM (UTC-4)</timestamp>", now),
            Utc.with_ymd_and_hms(2026, 9, 16, 19, 37, 0).unwrap().timestamp_millis()
        );
        assert_eq!(
            cursor_timestamp("<timestamp>Monday, Jan 5, 2026, 12:05 AM (UTC+0)</timestamp>", now),
            Utc.with_ymd_and_hms(2026, 1, 5, 0, 5, 0).unwrap().timestamp_millis()
        );
        assert_eq!(
            cursor_timestamp("<timestamp>Tuesday, Mar 3, 2026, 12:30 PM (UTC+5:30)</timestamp>", now),
            Utc.with_ymd_and_hms(2026, 3, 3, 7, 0, 0).unwrap().timestamp_millis()
        );
        assert_eq!(cursor_timestamp("<timestamp>Friday, Sep 16, 2099, 3:37 PM (UTC-4)</timestamp>", now), 0);
        assert_eq!(cursor_timestamp("no tag", now), 0);

        // cursor_transcript_busy (D11)
        let u = r#"{"role":"user","message":{"content":[{"type":"text","text":"go"}]}}"#;
        let a = r#"{"role":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#;
        let e = r#"{"type":"turn_ended","status":"success"}"#;
        assert!(!cursor_transcript_busy(&format!("{u}\n{a}\n{e}")));
        assert!(cursor_transcript_busy(&format!("{u}\n{a}\n\n")));
        assert!(!cursor_transcript_busy(u));
        assert!(!cursor_transcript_busy(""));
        assert!(!cursor_transcript_busy("{not json"));

        // cursor_current_chat
        let older = "11111111-1111-4111-8111-111111111111";
        let newer = "22222222-2222-4222-8222-222222222222";
        let (sid, path) = cursor_current_chat_with(
            Path::new("/base"),
            "/home/u/repos/app",
            |_| vec![older.into(), newer.into(), "bad".into()],
            |p| if p.to_string_lossy().contains(newer) { 2000 } else { 1000 },
        );
        assert_eq!(sid, newer);
        assert_eq!(
            path,
            PathBuf::from(format!("/base/projects/home-u-repos-app/agent-transcripts/{newer}/{newer}.jsonl"))
        );

        // E2E (D7)
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("cursor-work/my-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let encoded = cursor_workspace_dir(&repo.to_string_lossy());
        let chat = "9c5f00fd-a247-4c9c-ae2c-5188251d7b81";
        let tdir = dir.path().join(".cursor/projects").join(&encoded).join("agent-transcripts").join(chat);
        std::fs::create_dir_all(&tdir).unwrap();
        std::fs::create_dir_all(dir.path().join(".cursor/projects/empty-window")).unwrap();
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        std::fs::write(
            tdir.join(format!("{chat}.jsonl")),
            [
                serde_json::json!({
                    "role": "user",
                    "message": {"content": [{"type": "text", "text":
                        "<timestamp>Monday, Dec 28, 2026, 11:30 AM (UTC+0)</timestamp>\n<user_query>\nwire up the collector\n</user_query>"}]}
                }).to_string(),
                serde_json::json!({"role": "assistant", "message": {"content": [{"type": "text", "text": "on it"}]}}).to_string(),
                serde_json::json!({"type": "turn_ended", "status": "success"}).to_string(),
            ]
            .join("\n")
                + "\n",
        )
        .unwrap();

        let mut state = HistoryState::default();
        let out = super::super::collect_history(&ctx, &mut state);
        assert!(out.providers.cursor.present);
        assert_eq!(out.providers.cursor.sessions, Some(1));
        assert_eq!(out.providers.cursor.prompts, Some(1));
        assert_eq!(out.counts["cursor"].today, 1);
        let row = out.recent.iter().find(|r| r.provider == "cursor").unwrap();
        assert_eq!(row.session, chat);
        assert_eq!(row.text, "wire up the collector");
        assert!(row.project.contains("my-repo"));
        assert!(row.activity_cell >= 0);
    }

    #[test]
    fn kimi_history_reads_wire_skips_synthetic_and_slash() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let kdir = dir.path().join(".kimi-code");
        let sid = "kimi_session_12345";
        let wire_dir = kdir.join("sessions/wdhash").join(sid).join("agents/main");
        std::fs::create_dir_all(&wire_dir).unwrap();
        let work = dir.path().join("Code/kimi-proj");
        std::fs::write(
            kdir.join("session_index.jsonl"),
            serde_json::json!({"sessionId": sid, "workDir": work.to_string_lossy()}).to_string() + "\n",
        )
        .unwrap();
        std::fs::write(
            wire_dir.join("wire.jsonl"),
            [
                serde_json::json!({"type":"context.append_message","time":now - 30_000,"message":{"role":"user","content":[{"type":"text","text":"<system-reminder>ignore</system-reminder>"}]}}).to_string(),
                serde_json::json!({"type":"context.append_message","time":now - 20_000,"message":{"role":"user","content":[{"type":"text","text":"/clear"}]}}).to_string(),
                serde_json::json!({"type":"context.append_message","time":now - 10_000,"message":{"role":"user","content":[{"type":"text","text":"refactor the collector"}]}}).to_string(),
            ]
            .join("\n")
                + "\n",
        )
        .unwrap();

        let mut state = HistoryState::default();
        let out = super::super::collect_history(&ctx, &mut state);
        assert!(out.providers.kimi.present);
        assert_eq!(out.providers.kimi.prompts, Some(3));
        assert_eq!(out.counts["kimi"].today, 3);
        assert_eq!(out.recent.len(), 1);
        assert_eq!(out.recent[0].text, "refactor the collector");
        assert_eq!(out.recent[0].project, "~/Code/kimi-proj");
    }

    // Round 2 P1: unreadable Kimi wire.jsonl must not cache empty rows.
    #[test]
    fn kimi_unreadable_wire_does_not_cache_empty_and_recovers() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let kdir = dir.path().join(".kimi-code");
        let sid = "kimi_session_12345";
        let wire_dir = kdir.join("sessions/wdhash").join(sid).join("agents/main");
        std::fs::create_dir_all(&wire_dir).unwrap();
        let wire = wire_dir.join("wire.jsonl");
        std::fs::write(
            &wire,
            serde_json::json!({
                "type": "context.append_message",
                "time": now - 10_000,
                "message": {"role": "user", "content": [{"type": "text", "text": "kimi recovered"}]}
            })
            .to_string()
                + "\n",
        )
        .unwrap();

        std::fs::set_permissions(&wire, std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut state = HistoryState::default();
        let blocked = super::super::collect_history(&ctx, &mut state);
        assert_eq!(blocked.providers.kimi.prompts, Some(0));
        assert!(state.kimi_files.is_empty());

        std::fs::set_permissions(&wire, std::fs::Permissions::from_mode(0o600)).unwrap();
        let recovered = super::super::collect_history(&ctx, &mut state);
        assert_eq!(recovered.providers.kimi.prompts, Some(1));
        assert_eq!(recovered.recent.len(), 1);
        assert_eq!(recovered.recent[0].text, "kimi recovered");
        assert_eq!(state.kimi_files.len(), 1);
    }
}
