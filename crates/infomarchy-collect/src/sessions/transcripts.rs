//! Transcript-tail parsing per provider for live state: busy, attention,
//! activity time, model, session ids, Cursor dashed-cwd resolution,
//! `<timestamp>` parsing, `turn_ended` busy signal, Codex rollout headers
//! (including >4 KiB lines), and Pi/Grok helpers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, NaiveDate};
use infomarchy_core::redact::{home_relative, ui_string};
use regex::Regex;

use crate::sessions::procfs::{
    MAX_COLLECTION_ITEMS, file_modified_at, parse_json_bounded, plausible_timestamp,
    read_regular_file_head,
};
use crate::sessions::providers::clean_session_id;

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
static PI_SESSION_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"_([0-9A-Za-z][0-9A-Za-z_-]{7,127})\.jsonl$").expect("static regex")
});
static CURSOR_USER_QUERY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<user_query>([\s\S]*?)</user_query>").expect("static regex"));
static CURSOR_TS_STRIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<timestamp>[\s\S]*?</timestamp>").expect("static regex"));
static CURSOR_TS_PARSE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)<timestamp>[^<]*?([A-Za-z]{3})[a-z]*\s+(\d{1,2}),\s*(\d{4}),\s*(\d{1,2}):(\d{2})\s*(AM|PM)\s*\(UTC([+-]\d{1,2})(?::?(\d{2}))?\)",
    )
    .expect("static regex")
});

const CURSOR_MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// Live state extracted from a transcript tail.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscriptState {
    pub busy: bool,
    pub attention: String,
    pub attention_reason: String,
    pub attention_action: String,
    pub attention_detail: String,
    pub model: String,
    pub activity_at: i64,
    pub topic: String,
}

/// Parse a Claude JSONL tail for model, last activity timestamp, and turn state.
pub fn claude_tail_state(tail: &str) -> TranscriptState {
    let mut state = TranscriptState::default();
    let mut last_role = String::new();
    for line in tail.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Some(e) = parse_json_bounded(line, 4096, 16) else {
            continue;
        };
        if let Some(ts_str) = e.get("timestamp").and_then(|v| v.as_str())
            && let Ok(dt) = DateTime::parse_from_rfc3339(ts_str)
        {
            state.activity_at = state.activity_at.max(dt.timestamp_millis());
        }
        let model = e
            .get("message")
            .and_then(|m| m.get("model"))
            .or_else(|| {
                e.get("attachment")
                    .and_then(|a| a.get("identity"))
                    .and_then(|i| i.get("modelId"))
            })
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !model.is_empty() && model != "<synthetic>" {
            state.model = ui_string(model, 96);
        }
        if let Some(t) = e.get("type").and_then(|v| v.as_str()) {
            last_role = t.to_owned();
        } else if let Some(r) = e.get("role").and_then(|v| v.as_str()) {
            last_role = r.to_owned();
        }
    }
    state.busy = last_role == "tool_use" || last_role == "progress";
    state
}

/// Extract the last non-synthetic model name from transcript lines for `codex` or `claude`.
pub fn transcript_model(text: &str, provider: &str) -> String {
    let mut model = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Some(e) = parse_json_bounded(line, 4096, 16) else {
            continue;
        };
        let val = if provider == "codex" {
            if e.get("type").and_then(|v| v.as_str()) == Some("turn_context") {
                e.get("payload")
                    .and_then(|p| p.get("model"))
                    .and_then(|v| v.as_str())
            } else {
                None
            }
        } else {
            e.get("message")
                .and_then(|m| m.get("model"))
                .and_then(|v| v.as_str())
                .or_else(|| {
                    e.get("attachment")
                        .and_then(|a| a.get("identity"))
                        .and_then(|i| i.get("modelId"))
                        .and_then(|v| v.as_str())
                })
        };
        if let Some(m) = val
            && !m.is_empty()
            && m != "<synthetic>"
        {
            model = ui_string(m, 96);
        }
    }
    model
}

// ------------------------------------------------------------------- Cursor

/// Convert an absolute cwd into Cursor's dashed project directory name.
pub fn cursor_workspace_dir(cwd: &str) -> String {
    if !cwd.starts_with('/') {
        return String::new();
    }
    let trimmed = cwd.trim_end_matches('/').trim_start_matches('/');
    trimmed.replace('/', "-")
}

/// Validate a Cursor chat directory name as a clean session id.
pub fn cursor_chat_id(dir: &str) -> String {
    clean_session_id(dir)
}

/// Resolve Cursor's ambiguous dashed project directory name back to an absolute path
/// using `exists` (shortest existing segment at each step).
pub fn cursor_project_path(dir: &str, exists: impl Fn(&str) -> bool) -> String {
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

/// Unwrap `<user_query>` or strip `<timestamp>` from a Cursor user message.
pub fn cursor_user_text(message: &serde_json::Value) -> String {
    let Some(content) = message.get("content") else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(s) = content.as_str() {
        parts.push(s);
    } else if let Some(arr) = content.as_array() {
        for block in arr {
            if block.get("type").and_then(|v| v.as_str()) == Some("text")
                && let Some(t) = block.get("text").and_then(|v| v.as_str())
            {
                parts.push(t);
            }
        }
    }
    let joined = parts.join(" ");
    if let Some(caps) = CURSOR_USER_QUERY_RE.captures(&joined) {
        caps[1].trim().to_owned()
    } else {
        CURSOR_TS_STRIP_RE.replace_all(&joined, " ").trim().to_owned()
    }
}

/// Parse Cursor's `<timestamp>Weekday, Mon D, YYYY, H:MM AM|PM (UTC±H[:MM])</timestamp>` tag.
pub fn cursor_timestamp_at(text: &str, now: i64) -> i64 {
    let Some(caps) = CURSOR_TS_PARSE_RE.captures(text) else {
        return 0;
    };
    let month_str = caps[1].to_ascii_lowercase();
    let Some(month_idx) = CURSOR_MONTHS.iter().position(|&m| m == month_str) else {
        return 0;
    };
    let Ok(day) = caps[2].parse::<u32>() else { return 0 };
    let Ok(year) = caps[3].parse::<i32>() else { return 0 };
    let Ok(raw_hour) = caps[4].parse::<u32>() else { return 0 };
    let Ok(minute) = caps[5].parse::<u32>() else { return 0 };
    let mut hour = raw_hour % 12;
    if caps[6].eq_ignore_ascii_case("PM") {
        hour += 12;
    }
    let sign: i64 = if caps[7].starts_with('-') { -1 } else { 1 };
    let Ok(off_h) = caps[7].trim_start_matches(['+', '-']).parse::<i64>() else {
        return 0;
    };
    let off_m: i64 = caps
        .get(8)
        .and_then(|m| m.as_str().parse::<i64>().ok())
        .unwrap_or(0);
    let offset_min = sign * (off_h * 60 + off_m);

    let Some(date) = NaiveDate::from_ymd_opt(year, (month_idx + 1) as u32, day) else {
        return 0;
    };
    let Some(dt) = date.and_hms_opt(hour, minute, 0) else {
        return 0;
    };
    let ms = dt.and_utc().timestamp_millis() - offset_min * 60_000;
    if plausible_timestamp(ms, now) { ms } else { 0 }
}

/// Convenience wrapper using the current wall clock.
pub fn cursor_timestamp(text: &str) -> i64 {
    cursor_timestamp_at(text, infomarchy_core::now_ms())
}

/// True when a Cursor transcript ends in an `assistant` turn with no trailing `turn_ended`.
pub fn cursor_transcript_busy(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    for line in lines.into_iter().rev() {
        let Some(entry) = parse_json_bounded(line, 4096, 12) else {
            continue;
        };
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj.get("type").and_then(|v| v.as_str()) == Some("turn_ended") {
            return false;
        }
        if let Some(role) = obj.get("role").and_then(|v| v.as_str())
            && !role.is_empty()
        {
            return role == "assistant";
        }
    }
    false
}

/// Testable Cursor current-chat selector (newest transcript mtime).
pub fn cursor_current_chat_with<L, M>(
    base: &str,
    cwd: &str,
    list: L,
    modified: M,
) -> (String, String)
where
    L: Fn(&str) -> Vec<String>,
    M: Fn(&str) -> i64,
{
    let ws_dir = cursor_workspace_dir(cwd);
    if ws_dir.is_empty() {
        return (String::new(), String::new());
    }
    let root = format!("{base}/projects/{ws_dir}/agent-transcripts");
    let mut best_session = String::new();
    let mut best_path = String::new();
    let mut best_at: i64 = -1;
    for chat in list(&root).into_iter().take(MAX_COLLECTION_ITEMS) {
        let session = cursor_chat_id(&chat);
        if session.is_empty() {
            continue;
        }
        let path = format!("{root}/{chat}/{chat}.jsonl");
        let at = modified(&path);
        if at > best_at {
            best_at = at;
            best_session = session;
            best_path = path;
        }
    }
    (best_session, best_path)
}

/// Find the newest Cursor transcript under `<base>/projects/<ws_dir>/agent-transcripts`.
pub fn cursor_current_chat(base: &Path, cwd: &str) -> (String, PathBuf) {
    let base_str = base.to_string_lossy();
    let (session, path) = cursor_current_chat_with(
        &base_str,
        cwd,
        |dir| {
            std::fs::read_dir(dir)
                .ok()
                .map(|rd| {
                    rd.flatten()
                        .filter_map(|e| e.file_name().into_string().ok())
                        .collect()
                })
                .unwrap_or_default()
        },
        |p| file_modified_at(Path::new(p)),
    );
    (session, PathBuf::from(path))
}

// ------------------------------------------------------------------- Codex rollouts

/// Metadata extracted from a Codex rollout file's `session_meta` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexRollout {
    pub path: PathBuf,
    pub cwd: String,
    pub started_at: i64,
}

/// Extract UUID session id from a `rollout-...-<uuid>.jsonl` filename.
pub fn rollout_session_id(file_name: &str) -> String {
    ROLLOUT_ID_RE
        .captures(file_name)
        .and_then(|c| c.get(1))
        .map(|m| clean_session_id(m.as_str()))
        .unwrap_or_default()
}

/// Extract `cwd` from the first (`session_meta`) line of a Codex rollout file.
/// Handles lines exceeding 4 KiB when given the full first line or a larger head.
pub fn rollout_cwd(head: &str) -> String {
    let line = head.split('\n').next().unwrap_or("");
    let Some(caps) = ROLLOUT_CWD_RE.captures(line) else {
        return String::new();
    };
    let quoted = format!("\"{}\"", &caps[1]);
    serde_json::from_str::<String>(&quoted).unwrap_or_default()
}

/// Extract leading `{"timestamp":"..."}` (epoch ms) from the first line of a Codex rollout.
pub fn rollout_started_at(head: &str) -> i64 {
    let line = head.split('\n').next().unwrap_or("");
    let Some(caps) = ROLLOUT_TS_RE.captures(line) else {
        return 0;
    };
    DateTime::parse_from_rfc3339(&caps[1])
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0)
}

/// Scan `<base>/sessions/YYYY/MM/DD/*.jsonl` (newest first, capped at 256 files),
/// handling `session_meta` header lines larger than 4 KiB.
pub fn codex_session_directories(base: &Path, home: &Path) -> HashMap<String, CodexRollout> {
    let mut out = HashMap::new();
    let root = base.join("sessions");
    let mut files = Vec::new();
    let home_str = home.to_string_lossy();

    let list_desc = |dir: &Path| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        names.reverse();
        names
    };

    'outer: for year in list_desc(&root).into_iter().take(4) {
        for month in list_desc(&root.join(&year)).into_iter().take(12) {
            for day in list_desc(&root.join(&year).join(&month)).into_iter().take(31) {
                let day_dir = root.join(&year).join(&month).join(&day);
                for file in list_desc(&day_dir)
                    .into_iter()
                    .filter(|f| f.ends_with(".jsonl"))
                    .take(MAX_COLLECTION_ITEMS)
                {
                    files.push(day_dir.join(file));
                    if files.len() >= MAX_COLLECTION_ITEMS {
                        break 'outer;
                    }
                }
            }
        }
    }

    for path in files.into_iter().take(MAX_COLLECTION_ITEMS) {
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let id = rollout_session_id(fname);
        if id.is_empty() || out.contains_key(&id) {
            continue;
        }
        // Read 64 KiB head first (handles large `instructions` fields > 4 KiB);
        // if line 1 still wasn't complete and cwd wasn't found, fall back to 256 KiB.
        let mut head = read_regular_file_head(&path, 64 * 1024).unwrap_or_default();
        let mut cwd = rollout_cwd(&head);
        if cwd.is_empty() && !head.contains('\n') && head.len() >= 64 * 1024 {
            head = read_regular_file_head(&path, 256 * 1024).unwrap_or_default();
            cwd = rollout_cwd(&head);
        }
        if !cwd.is_empty() {
            let started_at = rollout_started_at(&head);
            out.insert(
                id,
                CodexRollout {
                    path,
                    cwd: home_relative(&cwd, &home_str),
                    started_at,
                },
            );
        }
    }
    out
}

// ------------------------------------------------------------------- Pi / Grok helpers

/// Percent-decode a Grok encoded project directory name without throwing on stray `%`.
pub fn decode_project_dir(dir: &str) -> String {
    let bytes = dir.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return dir.to_owned();
            }
            let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) else {
                return dir.to_owned();
            };
            let Ok(val) = u8::from_str_radix(hex_str, 16) else {
                return dir.to_owned();
            };
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| dir.to_owned())
}

/// Extract the session id from a Pi transcript filename `<iso>_<id>.jsonl`.
pub fn pi_session_id_from_name(file_name: &str) -> String {
    PI_SESSION_NAME_RE
        .captures(file_name)
        .and_then(|c| c.get(1))
        .map(|m| clean_session_id(m.as_str()))
        .unwrap_or_default()
}

/// Extract text content from a Pi user message (string or array of `{type:"text",text}`).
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
        if block.get("type").and_then(|v| v.as_str()) == Some("text")
            && let Some(t) = block.get("text").and_then(|v| v.as_str())
        {
            parts.push(t);
        }
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn cursor_workspace_and_current_chat_c6_c7() {
        assert_eq!(cursor_workspace_dir("/home/u/repos/four-monorepo"), "home-u-repos-four-monorepo");
        assert_eq!(cursor_workspace_dir("/home/u/repos/app/"), "home-u-repos-app");
        assert_eq!(cursor_workspace_dir("relative/path"), "");
        assert_eq!(cursor_workspace_dir(""), "");

        let older = "11111111-1111-4111-8111-111111111111";
        let newer = "22222222-2222-4222-8222-222222222222";
        let (sess, path) = cursor_current_chat_with(
            "/base",
            "/home/u/repos/app",
            |_| vec![older.into(), newer.into(), "not-a-chat-id".into()],
            |p| if p.contains(newer) { 2000 } else { 1000 },
        );
        assert_eq!(sess, newer);
        assert_eq!(path, format!("/base/projects/home-u-repos-app/agent-transcripts/{newer}/{newer}.jsonl"));

        assert_eq!(cursor_current_chat_with("/base", "/home/u/repos/app", |_| vec![], |_| 0).0, "");
        assert_eq!(cursor_current_chat_with("/base", "", |_| vec![older.into()], |_| 1).0, "");
    }

    #[test]
    fn cursor_project_path_c8() {
        let tree: HashSet<&str> = [
            "/home",
            "/home/u",
            "/home/u/repos",
            "/home/u/repos/four-monorepo",
            "/home/u/repos/four-monorepo/four-os",
        ]
        .into_iter()
        .collect();
        let exists = |p: &str| tree.contains(p);
        assert_eq!(cursor_project_path("home-u-repos-four-monorepo", exists), "/home/u/repos/four-monorepo");
        assert_eq!(
            cursor_project_path("home-u-repos-four-monorepo-four-os", exists),
            "/home/u/repos/four-monorepo/four-os"
        );
        assert_eq!(cursor_project_path("home-u-repos", exists), "/home/u/repos");
        assert_eq!(cursor_project_path("home-u-repos-gone", exists), "");
        assert_eq!(cursor_project_path("empty-window", exists), "");
        assert_eq!(cursor_project_path(".agent-data-cleanup-2026-09-16", exists), "");
        assert_eq!(cursor_project_path("", exists), "");
        let huge = vec!["x"; 80].join("-");
        assert_eq!(cursor_project_path(&huge, exists), "");
    }

    #[test]
    fn cursor_user_text_timestamp_and_busy_d9_d10_d11() {
        // D9
        assert_eq!(
            cursor_user_text(&serde_json::json!({
                "content": [{ "type": "text", "text": "<timestamp>Wednesday, Sep 16, 2026, 3:37 PM (UTC-4)</timestamp>\n<user_query>\nload the startup context\n</user_query>" }]
            })),
            "load the startup context"
        );
        assert_eq!(cursor_user_text(&serde_json::json!({ "content": [{ "type": "text", "text": "plain prompt" }] })), "plain prompt");
        assert_eq!(cursor_user_text(&serde_json::json!({ "content": "plain string" })), "plain string");
        assert_eq!(cursor_user_text(&serde_json::json!({ "content": [{ "type": "text", "text": "<timestamp>x</timestamp>" }] })), "");
        assert_eq!(cursor_user_text(&serde_json::json!({ "content": [{ "type": "tool_use", "name": "Read" }] })), "");
        assert_eq!(cursor_user_text(&serde_json::Value::Null), "");

        // D9 rule-injected turns are preserved as-is
        let injected = serde_json::json!({
            "content": [{ "type": "text", "text": "<timestamp>Wednesday, Sep 16, 2026, 4:42 PM (UTC-4)</timestamp>\n<user_query>Briefly inform the user about the task result.</user_query>" }]
        });
        assert_eq!(cursor_user_text(&injected), "Briefly inform the user about the task result.");

        // D17: read_regular_file_head(4096) on a 512 KiB rollout still extracts cwd
        let tmp_d17 = tempfile::tempdir().unwrap();
        let big_path = tmp_d17.path().join("rollout-2026-01-01T00-00-00-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.jsonl");
        std::fs::write(&big_path, format!("{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":\"/home/dev/Work\"}}}}\n{}", "z".repeat(512 * 1024))).unwrap();
        let head = read_regular_file_head(&big_path, 4096).unwrap();
        assert_eq!(head.len(), 4096);
        assert_eq!(rollout_cwd(&head), "/home/dev/Work");

        // D10
        let now = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap().and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis();
        assert_eq!(
            cursor_timestamp_at("<timestamp>Wednesday, Sep 16, 2026, 3:37 PM (UTC-4)</timestamp>", now),
            NaiveDate::from_ymd_opt(2026, 9, 16).unwrap().and_hms_opt(19, 37, 0).unwrap().and_utc().timestamp_millis()
        );
        assert_eq!(
            cursor_timestamp_at("<timestamp>Monday, Jan 5, 2026, 12:05 AM (UTC+0)</timestamp>", now),
            NaiveDate::from_ymd_opt(2026, 1, 5).unwrap().and_hms_opt(0, 5, 0).unwrap().and_utc().timestamp_millis()
        );
        assert_eq!(
            cursor_timestamp_at("<timestamp>Tuesday, Mar 3, 2026, 12:30 PM (UTC+5:30)</timestamp>", now),
            NaiveDate::from_ymd_opt(2026, 3, 3).unwrap().and_hms_opt(7, 0, 0).unwrap().and_utc().timestamp_millis()
        );
        assert_eq!(cursor_timestamp_at("<timestamp>sometime last week</timestamp>", now), 0);
        assert_eq!(cursor_timestamp_at("no tag here", now), 0);
        assert_eq!(cursor_timestamp_at("<timestamp>Friday, Sep 16, 2099, 3:37 PM (UTC-4)</timestamp>", now), 0);

        // D11
        let user = r#"{"role":"user","message":{"content":[{"type":"text","text":"go"}]}}"#;
        let assistant = r#"{"role":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#;
        let ended = r#"{"type":"turn_ended","status":"success"}"#;
        assert!(!cursor_transcript_busy(&format!("{user}\n{assistant}\n{ended}")));
        assert!(cursor_transcript_busy(&format!("{user}\n{assistant}")));
        assert!(cursor_transcript_busy(&format!("{user}\n{assistant}\n\n")));
        assert!(!cursor_transcript_busy(user));
        assert!(!cursor_transcript_busy(""));
        assert!(!cursor_transcript_busy("{not json"));
    }

    #[test]
    fn codex_rollout_and_large_header_c10_d15_d16_d17() {
        assert_eq!(
            rollout_session_id("rollout-2026-08-30T17-03-16-01a0547b-d5fb-7923-afd8-5e3a8ee3e715.jsonl"),
            "01a0547b-d5fb-7923-afd8-5e3a8ee3e715"
        );
        assert_eq!(rollout_session_id("history.jsonl"), "");

        assert_eq!(
            rollout_cwd("{\"type\":\"session_meta\",\"payload\":{\"session_id\":\"x\",\"cwd\":\"/home/dev/Projects/thing\"}}\n{\"cwd\":\"/wrong\"}"),
            "/home/dev/Projects/thing"
        );
        assert_eq!(rollout_cwd(r#"{"payload":{"cwd":"/tmp/a b"}}"#), "/tmp/a b");
        assert_eq!(rollout_cwd("not json"), "");

        // C10: header line > 4 KiB with instructions BEFORE cwd still resolves!
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sessions/2026/10/15");
        std::fs::create_dir_all(&dir).unwrap();
        let id = "aaaaaaaa-1234-cccc-dddd-eeeeeeeeeeee";
        let line = serde_json::json!({
            "timestamp": "2026-10-15T00:00:00Z",
            "type": "session_meta",
            "payload": {
                "instructions": "x".repeat(5000),
                "cwd": "/tmp/recon_codex"
            }
        });
        std::fs::write(dir.join(format!("rollout-2026-10-15T00-00-00-{id}.jsonl")), format!("{line}\n")).unwrap();
        let rollouts = codex_session_directories(tmp.path(), tmp.path());
        assert_eq!(rollouts[id].cwd, "/tmp/recon_codex");
        assert!(rollouts[id].started_at > 0);
    }

    #[test]
    fn transcript_model_d18_and_helpers_d6_d12() {
        assert_eq!(
            transcript_model(r#"{"type":"turn_context","payload":{"model":"example-model"}}"#, "codex"),
            "example-model"
        );
        assert_eq!(
            transcript_model(r#"{"type":"assistant","message":{"model":"example-model"}}"#, "claude"),
            "example-model"
        );
        assert_eq!(
            transcript_model(r#"{"type":"user","message":{"content":"\"model\":\"fake\""}}"#, "claude"),
            ""
        );

        assert_eq!(decode_project_dir("100%home%2Fpi"), "100%home%2Fpi");
        assert_eq!(decode_project_dir("%2Fhome%2Fdev"), "/home/dev");

        assert_eq!(
            pi_session_id_from_name("2026-09-07T03-41-23-789Z_01a079f4-d5cd-7401-b539-8d9e6d780c9f.jsonl"),
            "01a079f4-d5cd-7401-b539-8d9e6d780c9f"
        );
        assert_eq!(pi_user_text(&serde_json::json!({"role":"user","content":"plain"})), "plain");
        assert_eq!(
            pi_user_text(&serde_json::json!({"role":"user","content":[{"type":"text","text":"hello"},{"type":"image","data":"x"}]})),
            "hello"
        );
    }
}
