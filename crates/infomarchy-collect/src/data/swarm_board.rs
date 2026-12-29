//! SWARM BOARD — full port of `swarm-board.ts` (Nathan's local customization).
//!
//! Reads (never writes) `~/.gemini/antigravity-cli/brain/<swarm>/.system_generated/swarm/`
//! and each member's transcript tail. Run-state and gist rules mirror agy's own
//! swarm sidecar (`main.mjs`: turnEnded, backgroundCommands, activeBackgroundCommands,
//! describeToolCall; `hive.js`: fallbackState, isDonePost, briefOf).
//!
//! Persists incremental board offsets and transcript summaries in
//! `STATE_DIR/swarm-board-cache.json` (same JSON schema as TS) via
//! `util::write_private_state_file` (0600 atomic).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

use chrono::{Local, NaiveDateTime, TimeZone};
use infomarchy_core::swarm::{
    MemberState, Swarm, SwarmBoardState, SwarmBrief, SwarmCounts, SwarmMember, SwarmPost,
    SwarmThread,
};
use nix::fcntl::OFlag;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::CollectContext;
use crate::util;

pub const MAX_SWARMS: usize = 4;
pub const SHOWN_SWARMS: usize = 2;
pub const MAX_MEMBERS: usize = 40;
pub const MAX_POSTS: usize = 12;

const MAX_CANDIDATES: usize = 12;
const MAX_RETIRED: usize = 40;
const BOARD_FULL_READ: usize = 8 * 1024 * 1024;
const TRANSCRIPT_TAIL: usize = 512 * 1024;
const LIVE_WINDOW_MS: i64 = 15 * 60_000;
const FINISHED_UNLOCKED_MS: i64 = 2 * 60_000;
const FINISHED_LOCKED_MS: i64 = 30 * 60_000;
const IDLE_LOCKED_MS: i64 = 4 * 3_600_000;
const PLAN_STALE_GAP_MS: i64 = 24 * 3_600_000;
const STALE_MS: i64 = 10 * 60_000;
const STEP_ERROR_SETTLE_MS: i64 = 60_000;
const SWARM_CACHE_FILE: &str = "swarm-board-cache.json";

static ROLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(narrator|monitor)(-\d+)?$").expect("static regex"));
static MONITOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^monitor(-\d+)?$").expect("static regex"));
static ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{8,64}$").expect("static regex"));
static BACKTICK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`([^`]+)`").expect("static regex"));
static BOLD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*([^*]+)\*\*").expect("static regex"));
static WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("static regex"));
static PATH_CANDIDATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:~|/)(?:/?[A-Za-z0-9_.@+-]+){3,}/?").expect("static regex"));
static MENTIONS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:@#?[A-Za-z0-9_-]+[\s,:–—-]*)+").expect("static regex"));
static SINGLE_MENTION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@#?([A-Za-z0-9_-]+)").expect("static regex"));
static TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*\*?\[([^\]\n]{1,32})\]\*?[\s:,–—-]*").expect("static regex")
});
static PROVENANCE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*\*?\((?:report\s+)?(?:from|via)\b[^)]*\)\*?:?").expect("static regex")
});
static LIST_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*(?:[-*]|#+|\d+\.)\s+").expect("static regex"));
static DONE_POST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(@[A-Za-z0-9_-]+[\s,:–—-]*)*(?:\*\*|\*|`|_)?\[done\]").expect("static regex")
});
static BRIEF_LEAD_MENTION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@\S+[\s,:]*").expect("static regex"));
static BRIEF_PAREN_YOU_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*\((?:you\b|your\b)[^)]*\)").expect("static regex"));
static BRIEF_PAREN_YOU_END_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*\((?:you\b|your\b)[^)]*$").expect("static regex"));
static BRIEF_BOILERPLATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:you\s+(?:are|own|handle|drive|run|lead|manage)|your\s+(?:role|job|task|assignment|goal|focus)\s+is(?:\s+to)?|assignment\s*:|role\s*:|task\s*:)\s*")
        .expect("static regex")
});
static BRIEF_ARTICLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:the|a|an|this\s+swarm's)\s+").expect("static regex"));
static BRIEF_ASSIGN_MENTION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@([A-Za-z0-9_-]+)").expect("static regex"));
static BACKGROUND_TASK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"background task with task id: (\S+)").expect("static regex"));
static TASKS_STOPPED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[Notice\] All your (?:subagents and )?background tasks have been stopped")
        .expect("static regex")
});
static MESSAGE_ENVELOPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)^\[Message\] (?:timestamp=\S+ )?sender=(\S+) (?:priority=\S+ )?content=(.*)$")
        .expect("static regex")
});
static BLOCKED_Q_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\?|could you|can you|please|ping me|waiting on").expect("static regex")
});
static STALL_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\[stall\]").expect("static regex"));

const SYSTEM_MSG_TAG: &str = "\n<SYSTEM_MESSAGE>\n";

// ---------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------

pub fn unquote(v: Option<&Value>) -> String {
    let Some(val) = v else { return String::new() };
    let s = match val {
        Value::String(s) => s.trim().to_owned(),
        Value::Null => return String::new(),
        other => other.to_string(),
    };
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        serde_json::from_str::<String>(&s)
            .unwrap_or_else(|_| s.get(1..s.len() - 1).unwrap_or(s.as_str()).to_owned())
    } else {
        s
    }
}

fn cap_chars_ellipsis(s: &str, max_len: usize) -> String {
    if max_len == 0 {
        return String::new();
    }
    if s.chars().count() <= max_len {
        return s.to_owned();
    }
    let prefix: String = s.chars().take(max_len - 1).collect();
    format!("{}…", prefix.trim_end())
}

/// Scrub control chars, flatten inline backticks/bold, collapse whitespace, cap with `…`.
pub fn one_line(s: &str, max_len: usize) -> String {
    let scrubbed = infomarchy_core::redact::ui_string(s, 4096);
    let a = BACKTICK_RE.replace_all(&scrubbed, "$1");
    let b = BOLD_RE.replace_all(&a, "$1");
    let c = WS_RE.replace_all(&b, " ");
    cap_chars_ellipsis(c.trim(), max_len)
}

/// `"/home/x/quant/sandbox/a/b.py"` -> `"…/a/b.py"`. Only absolute or `~` paths
/// of three or more segments; short paths remain intact.
pub fn shorten_paths(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last = 0usize;
    let bytes = s.as_bytes();
    for m in PATH_CANDIDATE_RE.find_iter(s) {
        let start = m.start();
        let matched = m.as_str();
        // Emulate JS lookbehind `(?<![\w.~])\/`: if match starts with `/`,
        // reject when preceded by ASCII word char, `.`, or `~`.
        if matched.starts_with('/') && start > 0 {
            let prev = bytes[start - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'.' || prev == b'~' {
                continue;
            }
        }
        out.push_str(&s[last..start]);
        let parts: Vec<&str> = matched
            .split('/')
            .filter(|p| !p.is_empty() && *p != "~")
            .collect();
        if parts.len() > 2 {
            out.push_str("…/");
            out.push_str(parts[parts.len() - 2]);
            out.push('/');
            out.push_str(parts[parts.len() - 1]);
        } else {
            out.push_str(matched);
        }
        last = m.end();
    }
    out.push_str(&s[last..]);
    out
}

/// Sentence ends at `.!?` followed by whitespace and `[A-Z0-9(\[*"'`#@]`.
fn first_sentence(s: &str) -> &str {
    let bytes = s.as_bytes();
    let len = bytes.len();
    for i in 1..len {
        let b = bytes[i];
        if b == b'.' || b == b'!' || b == b'?' {
            let mut j = i + 1;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j > i + 1 && j < len {
                let next = bytes[j];
                if next.is_ascii_uppercase()
                    || next.is_ascii_digit()
                    || matches!(next, b'(' | b'[' | b'*' | b'"' | b'\'' | b'`' | b'#' | b'@')
                {
                    return &s[..=i];
                }
            }
        }
    }
    s
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanedPost {
    pub tag: String,
    pub text: String,
    pub to: Vec<String>,
}

/// Strip leading `@mentions`, lift leading `[tag]`, drop bold/backticks and
/// provenance notes, shorten absolute paths, optionally keep only first sentence.
pub fn clean_post(raw: &str, cap: usize, sentence: bool) -> CleanedPost {
    let mut s = raw;
    let mut to = Vec::new();
    if let Some(m) = MENTIONS_RE.find(s) {
        let lead = m.as_str();
        for c in SINGLE_MENTION_RE.captures_iter(lead) {
            if let Some(name) = c.get(1) {
                to.push(name.as_str().to_owned());
            }
        }
        s = &s[m.end()..];
    }
    let stripped_md = s.replace("**", "").replace("__", "").replace('`', "");
    let mut rest = stripped_md.as_str();
    let mut tag = String::new();
    if let Some(caps) = TAG_RE.captures(rest) {
        if let Some(t) = caps.get(1) {
            tag = t.as_str().trim().to_ascii_lowercase();
        }
        rest = &rest[caps.get(0).unwrap().end()..];
    }
    let no_prov = PROVENANCE_RE.replace_all(rest, " ");
    let no_list = LIST_PREFIX_RE.replace_all(&no_prov, "");
    let collapsed = WS_RE.replace_all(&no_list, " ");
    let scrubbed = infomarchy_core::redact::ui_string(collapsed.trim(), 2048);
    let shortened = shorten_paths(&scrubbed);
    let final_ref = if sentence { first_sentence(&shortened) } else { shortened.as_str() };
    let text = cap_chars_ellipsis(final_ref, cap);
    CleanedPost { tag, text, to }
}

pub fn is_done_post(text: &str) -> bool {
    DONE_POST_RE.is_match(text)
}

fn split_first_brief_sentence(s: &str) -> &str {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'\n' {
            return &s[..i];
        }
        if bytes[i].is_ascii_whitespace() && i > 0 && matches!(bytes[i - 1], b'.' | b'!' | b'?') {
            return &s[..i];
        }
    }
    s
}

fn strip_leading_member_name(s: &str, name: &str) -> String {
    if name.is_empty() {
        return s.to_owned();
    }
    let mut idx = 0usize;
    let bytes = s.as_bytes();
    while idx < bytes.len() && matches!(bytes[idx], b'`' | b'\'' | b'"' | b'*') {
        idx += 1;
    }
    if idx < bytes.len() && bytes[idx] == b'@' {
        idx += 1;
    }
    let rem = s.get(idx..).unwrap_or("");
    if !rem
        .get(..name.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(name))
    {
        return s.to_owned();
    }
    let after_name = idx + name.len();
    if after_name < bytes.len() {
        let next = bytes[after_name];
        if next.is_ascii_alphanumeric() || next == b'_' || next == b'-' {
            return s.to_owned();
        }
    }
    let mut cur = after_name;
    while cur < bytes.len() && matches!(bytes[cur], b'`' | b'\'' | b'"' | b'*') {
        cur += 1;
    }
    let mut tail = s.get(cur..).unwrap_or("").trim_start();
    if let Some(rest) = tail.strip_prefix([',', ':', '-', '–', '—']) {
        tail = rest.trim_start();
    } else if tail
        .get(..2)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("is"))
        && tail
            .as_bytes()
            .get(2)
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
    {
        tail = tail.get(2..).unwrap_or("").trim_start();
    }
    tail.to_owned()
}

/// `hive.js` `briefOf`: first sentence of the coordinator's brief minus
/// `"You are <name>, ..."` boilerplate.
pub fn brief_of(text: &str, name: &str) -> String {
    let no_mention = BRIEF_LEAD_MENTION_RE.replace(text, "");
    let no_bold = BOLD_RE.replace_all(&no_mention, "$1");
    let first = split_first_brief_sentence(&no_bold);
    let p1 = BRIEF_PAREN_YOU_RE.replace_all(first, "");
    let p2 = BRIEF_PAREN_YOU_END_RE.replace_all(&p1, "");
    let no_boil = BRIEF_BOILERPLATE_RE.replace(&p2, "");
    let no_name = strip_leading_member_name(&no_boil, name);
    let no_md = no_name.replace("**", "").replace("__", "").replace('`', "");
    let no_art = BRIEF_ARTICLE_RE.replace(&no_md, "");
    let collapsed = WS_RE.replace_all(&no_art, " ");
    let shortened = shorten_paths(collapsed.trim());
    let words: Vec<&str> = shortened.split(' ').filter(|w| !w.is_empty()).collect();
    let trimmed = if words.len() > 16 {
        let joined = words[..16].join(" ");
        format!("{}…", joined.trim_end_matches([',', ';', ':', '.']))
    } else {
        words.join(" ").trim_end_matches(['.', ':']).to_owned()
    };
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(first_ch) => format!("{}{}", first_ch.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Transcript: run state (ported from agy main.mjs)
// ---------------------------------------------------------------------------

pub fn describe_tool_call(tc: &Value) -> String {
    let name = tc.get("name").and_then(|v| v.as_str()).unwrap_or("");
    if name.is_empty() {
        return String::new();
    }
    match name {
        "swarm_wait" => return "Waiting for posts".into(),
        "read_board" => return "Reading the board".into(),
        "post_message" => return "Posting to the board".into(),
        _ => {}
    }
    let empty = serde_json::Map::new();
    let args = tc.get("args").and_then(|v| v.as_object()).unwrap_or(&empty);
    let summary = {
        let s = unquote(args.get("toolSummary"));
        if !s.is_empty() { s } else { unquote(args.get("toolAction")) }
    };
    if !summary.is_empty() {
        return one_line(&summary, 96);
    }
    let path = {
        let p = unquote(args.get("Path"));
        if !p.is_empty() {
            p
        } else {
            let p2 = unquote(args.get("AbsolutePath"));
            if !p2.is_empty() { p2 } else { unquote(args.get("TargetFile")) }
        }
    };
    if !path.is_empty() {
        let verb = match name {
            "read_file" => Some("Read"),
            "write_file" => Some("Write"),
            "edit_file" => Some("Edit"),
            _ => None,
        };
        if let Some(v) = verb {
            let leaf = path.rsplit('/').next().unwrap_or(&path);
            return format!("{v} {leaf}");
        }
    }
    if name == "code_search"
        && let Some(q) = args.get("Query")
    {
        return one_line(&format!("Search {}", unquote(Some(q))), 96);
    }
    if name == "swarm"
        && let Some(action) = args.get("action")
    {
        return one_line(
            &format!("swarm {} {}", unquote(Some(action)), unquote(args.get("name"))),
            96,
        );
    }
    name.to_owned()
}

fn thinking_heading(thinking: Option<&Value>) -> String {
    let Some(text) = thinking.and_then(|v| v.as_str()) else {
        return String::new();
    };
    let mut last = String::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(inner) = t.strip_prefix("**").and_then(|x| x.strip_suffix("**")) {
            let len = inner.chars().count();
            if (3..=96).contains(&len) && !inner.contains('*') {
                last = one_line(inner, 96);
            }
        }
    }
    last
}

fn parse_obj(line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line).ok()?;
    v.is_object().then_some(v)
}

/// Render-only SYSTEM_SDK UI cards appended after a turn ends must not wake a
/// parked member or mask its last real step.
pub fn is_ui_only_system_message(step: &Value) -> bool {
    let Some(obj) = step.as_object() else { return false };
    let no_error = obj
        .get("error")
        .is_none_or(|e| e.is_null() || e == &Value::Bool(false) || e == &Value::String(String::new()));
    let empty_content = obj
        .get("content")
        .is_none_or(|c| c.is_null() || c.as_str() == Some(""));
    let empty_media = obj
        .get("media")
        .and_then(|m| m.as_array())
        .is_none_or(|a| a.is_empty());
    obj.get("type").and_then(|v| v.as_str()) == Some("SYSTEM_MESSAGE")
        && obj.get("source").and_then(|v| v.as_str()) == Some("SYSTEM_SDK")
        && obj.get("status").and_then(|v| v.as_str()) == Some("DONE")
        && no_error
        && empty_content
        && empty_media
}

/// True iff the newest step ends a turn: final reply with no tool calls, or a
/// tool batch including `swarm_wait` whose own result is `DONE`.
pub fn turn_ended(lines: &[String]) -> bool {
    let mut results: Vec<Value> = Vec::new();
    for line in lines.iter().rev() {
        let Some(step) = parse_obj(line) else {
            return false;
        };
        if is_ui_only_system_message(&step) {
            continue;
        }
        let kind = step.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if kind == "GENERIC" {
            results.insert(0, step);
            continue;
        }
        if kind != "PLANNER_RESPONSE" {
            return false;
        }
        let calls = step
            .get("tool_calls")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if calls.is_empty() {
            return results.is_empty();
        }
        let wait_idx = calls
            .iter()
            .position(|c| c.get("name").and_then(|v| v.as_str()) == Some("swarm_wait"));
        return match wait_idx {
            Some(idx) => {
                results.len() >= calls.len()
                    && results[idx].get("status").and_then(|v| v.as_str()) == Some("DONE")
            }
            None => false,
        };
    }
    false
}

struct StopNotice {
    all: bool,
    task_id: String,
}

fn stop_from_message(sender: &str, content: &str) -> StopNotice {
    let all = sender == "system" && TASKS_STOPPED_RE.is_match(content);
    let task_id = if !sender.is_empty() && content.starts_with(&format!("Task id \"{sender}\" ")) {
        sender.to_owned()
    } else {
        String::new()
    };
    StopNotice { all, task_id }
}

fn stop_from_system_step(step_content: &str) -> Option<StopNotice> {
    let mut body = step_content;
    if body.starts_with("The following is a <SYSTEM_MESSAGE>")
        && let Some(pos) = body.find(SYSTEM_MSG_TAG)
    {
        body = &body[pos + SYSTEM_MSG_TAG.len()..];
    }
    let caps = MESSAGE_ENVELOPE_RE.captures(body)?;
    Some(stop_from_message(&caps[1], &caps[2]))
}

fn parse_step_index(step: &Value) -> Option<i64> {
    match step.get("step_index")? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// `[taskId, label]` of non-daemon `run_command` calls still running in the
/// background, oldest first.
pub fn background_commands(lines: &[String]) -> Vec<(String, String)> {
    if !lines.iter().any(|l| BACKGROUND_TASK_RE.is_match(l)) {
        return Vec::new();
    }
    // Preserve insertion order with IndexMap
    let mut running: indexmap::IndexMap<String, String> = indexmap::IndexMap::new();
    let mut calls: Vec<Value> = Vec::new();
    let mut planner_index: Option<i64> = None;
    let mut results: usize = 0;

    for line in lines {
        let Some(step) = parse_obj(line) else {
            continue;
        };
        let content = step.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let step_index = parse_step_index(&step);
        match step.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "PLANNER_RESPONSE" => {
                calls = step
                    .get("tool_calls")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                planner_index = step_index;
                results = 0;
            }
            "GENERIC" => {
                let call_idx = match (step_index, planner_index) {
                    (Some(si), Some(pi)) if si > pi => Some((si - pi - 1) as usize),
                    _ => Some(results),
                };
                let call = call_idx.and_then(|i| calls.get(i));
                results += 1;

                if let Some(c) = call {
                    let cname = c.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let status = step.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    if cname == "manage_task"
                        && status == "DONE"
                        && unquote(c.get("args").and_then(|a| a.get("Action"))) == "kill"
                    {
                        let killed = unquote(c.get("args").and_then(|a| a.get("TaskId")));
                        let suffix = format!("/{killed}");
                        running.retain(|id, _| id != &killed && !id.ends_with(&suffix));
                    }
                    if status == "RUNNING"
                        && cname == "run_command"
                        && unquote(c.get("args").and_then(|a| a.get("IsDaemon"))) != "true"
                        && let Some(caps) = BACKGROUND_TASK_RE.captures(content)
                    {
                        running.insert(caps[1].to_owned(), describe_tool_call(c));
                    }
                }
            }
            "SYSTEM_MESSAGE" => {
                if let Some(stop) = stop_from_system_step(content) {
                    if stop.all {
                        running.clear();
                    }
                    if !stop.task_id.is_empty() {
                        running.shift_remove(&stop.task_id);
                    }
                }
            }
            _ => {}
        }
    }

    running.into_iter().collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSummary {
    pub idle: bool,
    pub activity: String,
    pub last_type: String,
    pub last_status: String,
    pub bg: Vec<(String, String)>,
}

pub fn summarize_lines(lines: &[String]) -> TranscriptSummary {
    let mut activity = String::new();
    let mut last_type = String::new();
    let mut last_status = String::new();
    let mut found_last = false;

    for line in lines.iter().rev() {
        let Some(step) = parse_obj(line) else {
            continue;
        };
        if is_ui_only_system_message(&step) {
            continue;
        }
        let kind = step.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if !found_last {
            found_last = true;
            last_type = kind.to_owned();
            last_status = step
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
        }
        if kind == "USER_INPUT" {
            break;
        }
        if kind != "PLANNER_RESPONSE" {
            continue;
        }
        let calls = step
            .get("tool_calls")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if calls
            .iter()
            .any(|tc| tc.get("name").and_then(|v| v.as_str()) == Some("swarm_wait"))
        {
            break;
        }
        let label = calls
            .iter()
            .rev()
            .map(describe_tool_call)
            .find(|l| !l.is_empty())
            .unwrap_or_default();
        let heading = thinking_heading(step.get("thinking"));
        if !label.is_empty() || !heading.is_empty() {
            activity = if !label.is_empty() { label } else { heading };
            break;
        }
    }

    let idle = turn_ended(lines);
    let bg = if idle { background_commands(lines) } else { Vec::new() };
    TranscriptSummary { idle, activity, last_type, last_status, bg }
}

/// Open a regular file with `O_NOFOLLOW | O_NONBLOCK`, rejecting symlinks,
/// FIFOs, sockets, and directories.
fn open_regular_nofollow(path: &Path) -> Option<(File, std::fs::Metadata)> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
        .ok()?;
    let meta = f.metadata().ok()?;
    meta.is_file().then_some((f, meta))
}

fn read_regular_string_limited(path: &Path, max_bytes: usize) -> Option<String> {
    let (mut f, meta) = open_regular_nofollow(path)?;
    if meta.len() > max_bytes as u64 {
        return None;
    }
    let mut out = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let room = max_bytes.saturating_sub(out.len());
        let to_read = chunk.len().min(room + 1);
        let n = f.read(&mut chunk[..to_read]).ok()?;
        if n == 0 {
            break;
        }
        if out.len() + n > max_bytes {
            return None;
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Drops background commands whose completion notice waits in `messages/undelivered/`.
pub fn active_background_commands(
    conv_dir: &Path,
    commands: &[(String, String)],
) -> Vec<(String, String)> {
    if commands.is_empty() {
        return Vec::new();
    }
    let dir = conv_dir.join(".system_generated/messages");
    let Ok(rd) = std::fs::read_dir(dir.join("undelivered")) else {
        return commands.to_vec();
    };
    let mut active: HashSet<&str> = commands.iter().map(|(id, _)| id.as_str()).collect();
    for entry in rd.filter_map(|e| e.ok()).take(256) {
        let Ok(id) = entry.file_name().into_string() else { continue };
        if id.is_empty() || id.starts_with('.') || id.contains('/') {
            continue;
        }
        let p = dir.join(format!("{id}.json"));
        let Some(txt) = read_regular_string_limited(&p, 512 * 1024) else { continue };
        let Some(msg) = parse_obj(&txt) else { continue };
        let sender = msg.get("sender").and_then(|v| v.as_str()).unwrap_or("");
        let content = msg.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let stop = stop_from_message(sender, content);
        if stop.all {
            return Vec::new();
        }
        if !stop.task_id.is_empty() {
            active.remove(stop.task_id.as_str());
        }
    }
    commands
        .iter()
        .filter(|(id, _)| active.contains(id.as_str()))
        .cloned()
        .collect()
}

fn mtime_ms(path: &Path) -> i64 {
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| !m.file_type().is_symlink() && m.is_file())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn bg_task_mtime(conv_dir: &Path, commands: &[(String, String)]) -> i64 {
    let mut newest = 0_i64;
    for (task_id, _) in commands {
        let leaf = task_id.rsplit('/').next().unwrap_or("");
        if leaf.is_empty() || leaf.starts_with('.') || leaf.contains("..") || leaf.contains('/') {
            continue;
        }
        let p = conv_dir.join(".system_generated/tasks").join(format!("{leaf}.log"));
        newest = newest.max(mtime_ms(&p));
    }
    newest
}

fn read_tail_lines(path: &Path, max_bytes: usize) -> Option<Vec<String>> {
    let (mut f, meta) = open_regular_nofollow(path)?;
    let size = meta.len() as usize;
    let start = size.saturating_sub(max_bytes);
    f.seek(SeekFrom::Start(start as u64)).ok()?;
    let mut buf = vec![0u8; size - start];
    let mut off = 0;
    while off < buf.len() {
        let n = f.read(&mut buf[off..]).ok()?;
        if n == 0 {
            break;
        }
        off += n;
    }
    let text = String::from_utf8_lossy(&buf[..off]);
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // torn first line
    }
    Some(lines.into_iter().filter(|l| !l.trim().is_empty()).collect())
}

// ---------------------------------------------------------------------------
// Board: incremental reader + persistent cache (exact TS JSON schema)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedPost {
    pub seq: u64,
    pub agent: String,
    pub text: String,
    pub time: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastByAgent {
    pub seq: u64,
    pub text: String,
    pub time: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefByAgent {
    pub text: String,
    pub brief: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorLast {
    pub seq: u64,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BoardCache {
    pub ino: u64,
    pub offset: u64,
    pub head: u64,
    pub max_team_seq: u64,
    pub last_by_agent: HashMap<String, LastByAgent>,
    pub brief_by_agent: HashMap<String, BriefByAgent>,
    pub recent: Vec<CachedPost>,
    pub monitor_last: Option<MonitorLast>,
    pub lead: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedTranscript {
    pub k: String,
    pub s: TranscriptSummary,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmCache {
    #[serde(default)]
    pub boards: HashMap<String, BoardCache>,
    #[serde(default)]
    pub transcripts: HashMap<String, CachedTranscript>,
}

pub fn empty_board_cache(lead: &str) -> BoardCache {
    BoardCache { lead: lead.to_owned(), ..Default::default() }
}

fn slice_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

pub fn index_post(c: &mut BoardCache, r: &Value) {
    let Some(obj) = r.as_object() else { return };
    let Some(agent) = obj.get("agent").and_then(|v| v.as_str()) else { return };
    let Some(seq) = obj.get("seq").and_then(|v| v.as_u64()) else { return };
    let text = slice_chars(obj.get("text").and_then(|v| v.as_str()).unwrap_or(""), 1200);
    let time = obj.get("time").and_then(|v| v.as_str()).unwrap_or("").to_owned();

    if seq > c.head {
        c.head = seq;
    }
    if MONITOR_RE.is_match(agent) {
        c.monitor_last = Some(MonitorLast { seq, text: slice_chars(&text, 400) });
        return;
    }
    if ROLE_RE.is_match(agent) {
        return;
    }
    if seq > c.max_team_seq {
        c.max_team_seq = seq;
    }
    c.last_by_agent.insert(
        agent.to_owned(),
        LastByAgent { seq, text: slice_chars(&text, 600), time: time.clone() },
    );
    if agent == c.lead
        && let Some(caps) = BRIEF_ASSIGN_MENTION_RE.captures(&text)
    {
        let target = caps[1].to_owned();
        let is_brief = obj.get("kind").and_then(|v| v.as_str()) == Some("brief");
        let replace = match c.brief_by_agent.get(&target) {
            None => true,
            Some(prev) => is_brief && !prev.brief,
        };
        if replace {
            c.brief_by_agent
                .insert(target, BriefByAgent { text: slice_chars(&text, 600), brief: is_brief });
        }
    }
    c.recent.push(CachedPost {
        seq,
        agent: agent.to_owned(),
        text: slice_chars(&text, 600),
        time,
    });
    if c.recent.len() > MAX_POSTS {
        let drop_n = c.recent.len() - MAX_POSTS;
        c.recent.drain(0..drop_n);
    }
}

/// Advance the board cache over bytes appended since `offset`. Restarts on
/// inode change or truncation; leaves any torn trailing line for the next tick.
pub fn sync_board(path: &Path, cache: Option<BoardCache>, lead: &str) -> BoardCache {
    let mut c = match cache {
        Some(b) if b.lead == lead => b,
        _ => empty_board_cache(lead),
    };
    if c.max_team_seq == 0 && !c.last_by_agent.is_empty() {
        c.max_team_seq = c.last_by_agent.values().map(|p| p.seq).max().unwrap_or(0);
    }

    let Some((mut f, st)) = open_regular_nofollow(path) else {
        return c;
    };
    let ino = st.ino();
    let size = st.len();
    if c.ino != ino || size < c.offset {
        c = empty_board_cache(lead);
    }
    c.ino = ino;

    let mut start = c.offset;
    let mut skip_first = false;
    if start == 0 && size > BOARD_FULL_READ as u64 {
        start = size - BOARD_FULL_READ as u64;
        skip_first = true;
    }
    let len = (size.saturating_sub(start) as usize).min(BOARD_FULL_READ);
    if len == 0 {
        return c;
    }
    if f.seek(SeekFrom::Start(start)).is_err() {
        return c;
    }
    let mut buf = vec![0u8; len];
    let mut off = 0usize;
    while off < len {
        match f.read(&mut buf[off..]) {
            Ok(0) => break,
            Ok(n) => off += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return c,
        }
    }
    let Some(end) = buf[..off].iter().rposition(|&b| b == b'\n') else {
        if skip_first {
            c.offset = start;
        }
        return c;
    };
    let chunk = String::from_utf8_lossy(&buf[..=end]);
    let mut lines = chunk.split('\n');
    if skip_first {
        lines.next();
    }
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(r) = parse_obj(line) {
            index_post(&mut c, &r);
        }
    }
    c.offset = start + end as u64 + 1;
    c
}

/// Parse board timestamps (`"YYYY-MM-DD HH:MM:SS"`, local time) to epoch ms.
pub fn board_time_ms(t: &str) -> Option<i64> {
    let trimmed = t.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace(' ', "T");
    if let Ok(ndt) = NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S") {
        return Local.from_local_datetime(&ndt).earliest().map(|d| d.timestamp_millis());
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&normalized) {
        return Some(dt.timestamp_millis());
    }
    None
}

// ---------------------------------------------------------------------------
// Swarm assembly & state rules
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Killed,
    Waiting,
    Working,
}

pub fn is_member_killed(m: &Value) -> bool {
    let Some(obj) = m.as_object() else { return false };
    obj.get("killed").and_then(|v| v.as_bool()).unwrap_or(false)
        || obj.get("phase").and_then(|v| v.as_str()) == Some("KILLED")
        || obj.get("desired_state").and_then(|v| v.as_str()) == Some("KILLED")
}

fn is_role_worker(name: &str, m: &Value) -> bool {
    let role = m.get("role").and_then(|v| v.as_str()).unwrap_or("");
    ROLE_RE.is_match(name) || (!role.is_empty() && role != "worker" && role != "coordinator")
}

pub fn run_state_of(m: &Value, tr_idle: Option<bool>) -> RunState {
    if is_member_killed(m) {
        return RunState::Killed;
    }
    match tr_idle {
        Some(true) => RunState::Waiting,
        Some(false) => RunState::Working,
        None => RunState::Waiting,
    }
}

/// `hive.js` `fallbackState`, with `[done]` checked before the peer-wait heuristic.
pub fn worker_state(
    run: RunState,
    last_post_text: Option<&str>,
    error: bool,
    closed: bool,
    blocked: bool,
) -> MemberState {
    if run == RunState::Killed {
        return MemberState::Done;
    }
    if error {
        return MemberState::Error;
    }
    if run == RunState::Working {
        return MemberState::Working;
    }
    let Some(text) = last_post_text else {
        return MemberState::Queued;
    };
    if closed || is_done_post(text) {
        return MemberState::Done;
    }
    if blocked {
        return MemberState::Waiting;
    }
    MemberState::Review
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanThread {
    pub id: String,
    pub title: String,
    pub tasks: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedPlan {
    pub threads: Vec<PlanThread>,
    pub tasks: HashMap<String, String>,
    pub title: String,
    pub goal: String,
}

/// Parse `plan.json` (both new `{goal, tasks, threads}` and legacy `{title, goal, groups}` schemas).
pub fn plan_threads(plan: Option<&Value>) -> ParsedPlan {
    let mut out = ParsedPlan::default();
    let Some(obj) = plan.and_then(|v| v.as_object()) else {
        return out;
    };
    let g = obj.get("goal");
    out.title = g
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("title"))
        .and_then(|v| v.as_str())
        .or_else(|| obj.get("title").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_owned();
    out.goal = g
        .and_then(|v| {
            v.as_object()
                .and_then(|o| o.get("line"))
                .and_then(|l| l.as_str())
                .or_else(|| v.as_str())
        })
        .unwrap_or("")
        .to_owned();

    if let Some(tasks_obj) = obj.get("tasks").and_then(|v| v.as_object()) {
        for (k, v) in tasks_obj {
            if let Some(s) = v.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    out.tasks.insert(k.clone(), t.to_owned());
                }
            }
        }
    }

    if let Some(arr) = obj.get("threads").and_then(|v| v.as_array()) {
        for (i, t) in arr.iter().enumerate() {
            let Some(tobj) = t.as_object() else { continue };
            let Some(title) = tobj.get("title").and_then(|v| v.as_str()) else { continue };
            if title.is_empty() {
                continue;
            }
            let Some(tarr) = tobj.get("tasks").and_then(|v| v.as_array()) else { continue };
            let id = tobj
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("t{i}"));
            let tasks = tarr
                .iter()
                .filter_map(|n| n.as_str().map(str::to_owned))
                .collect();
            out.threads.push(PlanThread { id, title: title.to_owned(), tasks });
        }
    } else if let Some(arr) = obj.get("groups").and_then(|v| v.as_array()) {
        // Older schema: {title, goal, groups: [{name, owner, summary}]}
        let mut by_title: HashMap<String, usize> = HashMap::new();
        for (i, gr) in arr.iter().enumerate() {
            let Some(gobj) = gr.as_object() else { continue };
            let Some(name) = gobj.get("name").and_then(|v| v.as_str()) else { continue };
            if name.is_empty() {
                continue;
            }
            let owner = gobj.get("owner").and_then(|v| v.as_str()).unwrap_or("");
            let idx = if let Some(&idx) = by_title.get(name) {
                idx
            } else {
                let idx = out.threads.len();
                out.threads.push(PlanThread {
                    id: format!("g{i}"),
                    title: name.to_owned(),
                    tasks: Vec::new(),
                });
                by_title.insert(name.to_owned(), idx);
                idx
            };
            if !owner.is_empty() {
                let tasks = &mut out.threads[idx].tasks;
                if !tasks.iter().any(|x| x == owner) {
                    tasks.push(owner.to_owned());
                }
                if let Some(summary) = gobj.get("summary").and_then(|v| v.as_str())
                    && !out.tasks.contains_key(owner)
                {
                    out.tasks.insert(owner.to_owned(), summary.trim().to_owned());
                }
            }
        }
    }
    out
}

fn read_json_bounded(path: &Path, limit: u64) -> Option<Value> {
    let txt = read_regular_string_limited(path, limit as usize)?;
    serde_json::from_str(&txt).ok()
}

fn transcript_summary(
    conv_dir: &Path,
    cache: &mut SwarmCache,
    used: &mut HashSet<String>,
) -> Option<(TranscriptSummary, i64)> {
    let path = conv_dir.join(".system_generated/logs/transcript.jsonl");
    let st = std::fs::symlink_metadata(&path).ok()?;
    if st.file_type().is_symlink() || !st.is_file() {
        return None;
    }
    let mtime = st
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let key_str = format!("{mtime}:{}", st.len());
    let path_key = path.to_string_lossy().into_owned();
    used.insert(path_key.clone());

    if let Some(hit) = cache.transcripts.get(&path_key)
        && hit.k == key_str
    {
        return Some((hit.s.clone(), mtime));
    }
    let Some(lines) = read_tail_lines(&path, TRANSCRIPT_TAIL) else {
        // Do NOT cache failed reads; preserve prior transcript summary (old key) so next tick retries.
        return cache.transcripts.get(&path_key).map(|hit| (hit.s.clone(), mtime));
    };
    let s = summarize_lines(&lines);
    cache
        .transcripts
        .insert(path_key, CachedTranscript { k: key_str, s: s.clone() });
    Some((s, mtime))
}

fn prune_board_cache(board: &mut BoardCache, keep_agents: &HashSet<String>) {
    board.last_by_agent.retain(|name, _| keep_agents.contains(name));
    board.brief_by_agent.retain(|name, _| keep_agents.contains(name));
}

#[derive(Debug, Clone, Default)]
pub struct BuiltSwarmMeta {
    pub any_working: bool,
    pub closed: bool,
    pub all_done: bool,
    pub board_mtime: i64,
    pub members_mtime: i64,
    pub last_post_at: i64,
    pub latest_member_active_at: i64,
}

/// Liveness windows (2m unlocked finished / 15m unlocked / 30m locked finished / 4h locked idle).
pub fn is_swarm_live(swarm: &Swarm, meta: &BuiltSwarmMeta, now: i64) -> bool {
    if meta.any_working {
        return true;
    }
    let effective_board_at = if meta.board_mtime > 0 {
        meta.board_mtime
    } else {
        meta.last_post_at
    };
    let locked = swarm.session_pid.is_some();
    if !locked {
        if meta.all_done {
            return effective_board_at > 0 && now - effective_board_at <= FINISHED_UNLOCKED_MS;
        }
        if swarm.head > 0 {
            return effective_board_at > 0 && now - effective_board_at <= LIVE_WINDOW_MS;
        }
        return meta.members_mtime > 0 && now - meta.members_mtime <= LIVE_WINDOW_MS;
    }
    if meta.all_done {
        return effective_board_at > 0 && now - effective_board_at <= FINISHED_LOCKED_MS;
    }
    if swarm.counts.review > 0 || swarm.counts.error > 0 || swarm.head == 0 {
        return true;
    }
    let active_at = effective_board_at.max(meta.latest_member_active_at);
    active_at > 0 && now - active_at <= IDLE_LOCKED_MS
}

struct MemberEval {
    name: String,
    role: String,
    run: RunState,
    activity: String,
    background: bool,
    error: bool,
    tr_mtime: i64,
    coordinator: bool,
}

fn build_swarm_with_meta(
    id: &str,
    brain_dir: &Path,
    now: i64,
    lock_pids: &HashMap<String, i32>,
    cache: &mut SwarmCache,
    used: &mut HashSet<String>,
) -> Option<(Swarm, BuiltSwarmMeta)> {
    let dir = brain_dir.join(id).join(".system_generated/swarm");
    let members_path = dir.join("members.json");
    let board_path = dir.join("board.jsonl");
    let plan_path = dir.join("plan.json");

    let roster = read_json_bounded(&members_path, 2 * 1024 * 1024)?;
    let roster_members = roster.get("members").and_then(|v| v.as_object())?;
    let roster_title = roster.get("title").and_then(|v| v.as_str()).unwrap_or("");

    let members_mtime = mtime_ms(&members_path);
    let board_mtime = mtime_ms(&board_path);
    let plan_mtime = mtime_ms(&plan_path);

    let raw_plan = plan_threads(read_json_bounded(&plan_path, 2 * 1024 * 1024).as_ref());
    let plan_stale =
        plan_mtime > 0 && board_mtime > 0 && (board_mtime - plan_mtime) > PLAN_STALE_GAP_MS;
    let plan = if plan_stale && !roster_title.is_empty() {
        ParsedPlan::default()
    } else {
        raw_plan
    };

    let all_names: Vec<String> = roster_members
        .iter()
        .filter(|(_, v)| v.is_object())
        .map(|(k, _)| k.clone())
        .collect();
    let lead = all_names
        .iter()
        .find(|n| {
            roster_members
                .get(*n)
                .and_then(|m| m.get("role"))
                .and_then(|r| r.as_str())
                == Some("coordinator")
        })
        .cloned()
        .unwrap_or_else(|| "coordinator".into());

    let prev_board = cache.boards.remove(id);
    let mut board = sync_board(&board_path, prev_board, &lead);

    // Separate killed from live workers BEFORE applying MAX_MEMBERS so retired
    // workers can never push active workers off the card.
    let mut killed_names: Vec<String> = Vec::new();
    let mut live_names: Vec<String> = Vec::new();
    for name in &all_names {
        let m = &roster_members[name];
        if is_role_worker(name, m) {
            continue;
        }
        if name != &lead && is_member_killed(m) {
            killed_names.push(name.clone());
        } else {
            live_names.push(name.clone());
        }
    }

    let mut plan_set: HashSet<&str> = plan.tasks.keys().map(String::as_str).collect();
    for t in &plan.threads {
        for n in &t.tasks {
            plan_set.insert(n.as_str());
        }
    }

    let selected_live: Vec<String> = if live_names.len() > MAX_MEMBERS {
        let mut non_lead: Vec<String> = live_names.iter().filter(|n| **n != lead).cloned().collect();
        let rank_of = |n: &str| {
            let m = &roster_members[n];
            let working = i32::from(m.get("wake_mode").and_then(|v| v.as_str()) == Some("working"));
            let planned = i32::from(plan_set.contains(n));
            let lp_seq = board.last_by_agent.get(n).map(|p| p.seq).unwrap_or(0);
            let read_seq = m.get("last_read_seq").and_then(|v| v.as_u64()).unwrap_or(0);
            let wait_since = m.get("wait_since").and_then(|v| v.as_u64()).unwrap_or(0);
            (working, planned, lp_seq.max(read_seq).max(wait_since))
        };
        non_lead.sort_by(|a, b| {
            let (wa, pa, sa) = rank_of(a);
            let (wb, pb, sb) = rank_of(b);
            wb.cmp(&wa)
                .then_with(|| pb.cmp(&pa))
                .then_with(|| sb.cmp(&sa))
                .then_with(|| a.cmp(b))
        });
        if live_names.iter().any(|n| n == &lead) {
            let mut v = Vec::with_capacity(MAX_MEMBERS);
            v.push(lead.clone());
            v.extend(non_lead.into_iter().take(MAX_MEMBERS - 1));
            v
        } else {
            non_lead.into_iter().take(MAX_MEMBERS).collect()
        }
    } else {
        live_names.clone()
    };

    // Evaluate run state for every selected live member
    let mut rows: Vec<MemberEval> = Vec::with_capacity(selected_live.len());
    for name in &selected_live {
        let m = &roster_members[name];
        let conv = m
            .get("conversation_id")
            .and_then(|v| v.as_str())
            .filter(|s| ID_RE.is_match(s))
            .unwrap_or("");
        let killed = is_member_killed(m);
        let conv_dir = (!conv.is_empty()).then(|| brain_dir.join(conv));
        let tr = if !killed
            && let Some(cdir) = &conv_dir
        {
            transcript_summary(cdir, cache, used)
        } else {
            None
        };

        let mut activity = tr.as_ref().map(|(s, _)| s.activity.clone()).unwrap_or_default();
        let mut idle = tr.as_ref().map(|(s, _)| s.idle);
        let mut background = false;
        let mut tr_mtime = tr.as_ref().map(|(_, mt)| *mt).unwrap_or(0);

        if let (Some((ts, _)), Some(cdir)) = (&tr, &conv_dir)
            && ts.idle
            && !ts.bg.is_empty()
        {
            let active = active_background_commands(cdir, &ts.bg);
            if !active.is_empty() {
                idle = Some(false);
                background = true;
                activity = active.last().unwrap().1.clone();
                tr_mtime = tr_mtime.max(bg_task_mtime(cdir, &active));
            }
        }

        let run = run_state_of(m, idle);
        let error = tr.as_ref().is_some_and(|(ts, mt)| {
            ts.last_type == "ERROR_MESSAGE"
                || (ts.last_status == "ERROR" && now - *mt >= STEP_ERROR_SETTLE_MS)
        });
        let role = if name == &lead {
            "coordinator".to_owned()
        } else {
            m.get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("worker")
                .to_owned()
        };
        rows.push(MemberEval {
            name: name.clone(),
            role,
            run,
            activity,
            background,
            error,
            tr_mtime,
            coordinator: name == &lead,
        });
    }

    let any_working = rows.iter().any(|r| r.run == RunState::Working);
    let last_lead = board.last_by_agent.get(&lead);
    let max_team_seq = board
        .max_team_seq
        .max(board.last_by_agent.values().map(|p| p.seq).max().unwrap_or(0));
    let lead_is_last = last_lead.is_some_and(|ll| ll.seq >= max_team_seq);
    let closed = !any_working
        && lead_is_last
        && last_lead.is_some_and(|ll| is_done_post(&ll.text));

    let retired_start = killed_names.len().saturating_sub(MAX_RETIRED);
    let mut retired: Vec<String> = killed_names[retired_start..].to_vec();
    let killed_count = killed_names.len() as u32;
    let mut counts = SwarmCounts {
        tasks: killed_count,
        done: killed_count,
        working: 0,
        review: 0,
        waiting: 0,
        queued: 0,
        retired: killed_count,
        error: 0,
    };

    let mut thread_of: HashMap<&str, &str> = HashMap::new();
    for t in &plan.threads {
        for n in &t.tasks {
            thread_of.entry(n.as_str()).or_insert(t.id.as_str());
        }
    }

    let mut state_by_name: HashMap<String, MemberState> = HashMap::new();
    let mut members: Vec<SwarmMember> = Vec::new();

    for r in &rows {
        let lp = board.last_by_agent.get(&r.name);
        let lp_ts = lp.and_then(|p| board_time_ms(&p.time));
        let active_at = {
            let m = r.tr_mtime.max(lp_ts.unwrap_or(0));
            (m > 0).then_some(m)
        };
        let state = if r.coordinator {
            if r.error {
                MemberState::Error
            } else if r.run == RunState::Working {
                MemberState::Working
            } else {
                MemberState::Waiting
            }
        } else {
            let mut blocked = false;
            if r.run == RunState::Waiting
                && let Some(p) = lp
                && !closed
            {
                let c = clean_post(&p.text, 400, false);
                if let Some(target) = c.to.iter().find(|n| *n != &r.name)
                    && BLOCKED_Q_RE.is_match(&c.text)
                {
                    let tp = board.last_by_agent.get(target);
                    blocked = tp.is_none_or(|x| x.seq <= p.seq);
                }
            }
            worker_state(
                r.run,
                lp.map(|p| p.text.as_str()),
                r.error && r.run != RunState::Killed,
                closed,
                blocked,
            )
        };

        state_by_name.insert(r.name.clone(), state);
        if !r.coordinator {
            counts.tasks += 1;
            if r.run == RunState::Killed {
                counts.retired += 1;
                if retired.len() < MAX_RETIRED {
                    retired.push(r.name.clone());
                }
            }
            match state {
                MemberState::Working => counts.working += 1,
                MemberState::Review => counts.review += 1,
                MemberState::Waiting => counts.waiting += 1,
                MemberState::Queued => counts.queued += 1,
                MemberState::Done => counts.done += 1,
                MemberState::Error => counts.error += 1,
                MemberState::Killed => {}
            }
        }
        if r.run == RunState::Killed {
            continue;
        }

        let stale = state == MemberState::Working
            && !r.background
            && r.tr_mtime > 0
            && (now - r.tr_mtime) > STALE_MS;

        let mut task = if r.coordinator {
            "Coordinator".to_owned()
        } else {
            plan.tasks.get(&r.name).cloned().unwrap_or_default()
        };
        if task.is_empty()
            && let Some(br) = board.brief_by_agent.get(&r.name)
        {
            task = brief_of(&br.text, &r.name);
        }

        let (now_str, tag) = if state == MemberState::Working && !r.activity.is_empty() {
            (shorten_paths(&one_line(&r.activity, 160)), String::new())
        } else if let Some(p) = lp {
            let c = clean_post(&p.text, 160, true);
            let txt = if r.coordinator && !c.to.is_empty() {
                let recipients: Vec<&str> = c.to.iter().take(2).map(String::as_str).collect();
                format!("→ {}: {}", recipients.join(", "), c.text)
            } else {
                c.text
            };
            (txt, c.tag)
        } else if state == MemberState::Working {
            ("working".to_owned(), String::new())
        } else {
            ("no posts yet".to_owned(), String::new())
        };

        members.push(SwarmMember {
            name: r.name.clone(),
            role: r.role.clone(),
            thread: thread_of.get(r.name.as_str()).copied().unwrap_or("").to_owned(),
            state,
            task: one_line(&task, 160),
            now: slice_chars(&now_str, 160),
            tag: slice_chars(&tag, 24),
            last_post_seq: lp.map(|p| p.seq),
            active_at,
            stale,
        });
    }

    // Prune retired/historical members from persisted board cache
    let mut keep_agents: HashSet<String> = HashSet::new();
    keep_agents.insert(lead.clone());
    for n in &live_names {
        keep_agents.insert(n.clone());
    }
    for p in &board.recent {
        keep_agents.insert(p.agent.clone());
    }
    prune_board_cache(&mut board, &keep_agents);

    // Reading order: coordinator, then plan thread order, then alphabetical
    let mut order: HashMap<&str, i64> = HashMap::new();
    order.insert(lead.as_str(), -1);
    let mut rank = 0_i64;
    for t in &plan.threads {
        for n in &t.tasks {
            order.entry(n.as_str()).or_insert_with(|| {
                let r = rank;
                rank += 1;
                r
            });
        }
    }
    members.sort_by(|a, b| {
        let ra = order.get(a.name.as_str()).copied().unwrap_or(1_000_000);
        let rb = order.get(b.name.as_str()).copied().unwrap_or(1_000_000);
        ra.cmp(&rb).then_with(|| a.name.cmp(&b.name))
    });

    let threads: Vec<SwarmThread> = plan
        .threads
        .iter()
        .map(|t| {
            let done = t
                .tasks
                .iter()
                .filter(|n| {
                    state_by_name.get(n.as_str()) == Some(&MemberState::Done)
                        || roster_members.get(n.as_str()).is_some_and(is_member_killed)
                })
                .count() as u32;
            SwarmThread {
                id: t.id.clone(),
                title: one_line(&t.title, 120),
                total: t.tasks.len() as u32,
                done,
            }
        })
        .collect();

    let recent_start = board.recent.len().saturating_sub(MAX_POSTS);
    let posts: Vec<SwarmPost> = board.recent[recent_start..]
        .iter()
        .rev()
        .map(|p| {
            let c = clean_post(&p.text, 300, false);
            let to = c.to.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            SwarmPost {
                seq: p.seq,
                ts: board_time_ms(&p.time),
                agent: p.agent.clone(),
                to,
                tag: slice_chars(&c.tag, 24),
                text: c.text,
            }
        })
        .collect();

    let stalled = board
        .monitor_last
        .as_ref()
        .is_some_and(|mon| STALL_TAG_RE.is_match(&mon.text) && mon.seq > max_team_seq);
    let last_post_ts = posts.first().and_then(|p| p.ts).unwrap_or(0);
    let latest_member_active_at = members
        .iter()
        .filter_map(|m| m.active_at)
        .max()
        .unwrap_or(0);
    let last_activity_at = {
        let m = last_post_ts.max(latest_member_active_at);
        (m > 0).then_some(m)
    };
    let all_done = closed
        || (counts.tasks > 0
            && counts.done >= counts.tasks
            && !any_working
            && counts.review == 0
            && counts.error == 0);

    let id_short = slice_chars(id, 8);
    let title_src = if !plan.title.is_empty() {
        plan.title.as_str()
    } else if !roster_title.is_empty() {
        roster_title
    } else {
        id_short.as_str()
    };

    let head = board.head;
    cache.boards.insert(id.to_owned(), board);

    let swarm = Swarm {
        id: id.to_owned(),
        title: one_line(title_src, 120),
        goal: one_line(&plan.goal, 200),
        head,
        last_activity_at,
        session_pid: lock_pids.get(id).copied(),
        stalled,
        counts,
        threads,
        members,
        retired,
        posts,
    };

    let meta = BuiltSwarmMeta {
        any_working,
        closed,
        all_done,
        board_mtime,
        members_mtime,
        last_post_at: if last_post_ts > 0 {
            last_post_ts
        } else if head > 0 {
            board_mtime
        } else {
            0
        },
        latest_member_active_at,
    };
    Some((swarm, meta))
}

/// Map swarm id -> pid of the `agy`/`antigravity` process holding `<presenceDir>/<id>.lock`.
pub fn presence_lock_pids(presence_dir: &Path, pids: Option<&[i32]>) -> HashMap<String, i32> {
    let mut out = HashMap::new();
    let owned_pids: Vec<i32>;
    let list: &[i32] = match pids {
        Some(p) => p,
        None => {
            owned_pids = std::fs::read_dir("/proc")
                .ok()
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .filter_map(|e| e.file_name().into_string().ok())
                        .filter_map(|n| n.parse::<i32>().ok())
                        .collect()
                })
                .unwrap_or_default();
            &owned_pids
        }
    };

    let prefix = format!("{}/", presence_dir.to_string_lossy().trim_end_matches('/'));
    for &pid in list {
        let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) else {
            continue;
        };
        let comm = comm.trim();
        if comm != "agy" && comm != "antigravity" {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        for fd in fds.filter_map(|e| e.ok()).take(4096) {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let t = target.to_string_lossy();
            if let Some(rest) = t.strip_prefix(&prefix)
                && let Some(id) = rest.strip_suffix(".lock")
                && ID_RE.is_match(id)
                && !out.contains_key(id)
            {
                out.insert(id.to_owned(), pid);
            }
        }
    }
    out
}

pub fn parse_swarm_cache(text: Option<&str>) -> SwarmCache {
    text.and_then(|t| serde_json::from_str::<SwarmCache>(t).ok())
        .unwrap_or_default()
}

/// Pure testable collector matching `collectSwarms({ agyDir, now, pids, cacheText })`.
pub fn collect_swarms_with_opts(
    agy_dir: &Path,
    now: i64,
    pids: Option<&[i32]>,
    cache_text: Option<&str>,
) -> (SwarmBoardState, String) {
    let brain_dir = agy_dir.join("brain");
    let mut cache = parse_swarm_cache(cache_text);
    let lock_pids = presence_lock_pids(&agy_dir.join("presence"), pids);

    let mut candidates: Vec<(String, i64, bool)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&brain_dir) {
        for entry in rd.filter_map(|e| e.ok()) {
            let Ok(id) = entry.file_name().into_string() else { continue };
            if !ID_RE.is_match(&id) {
                continue;
            }
            let dir = brain_dir.join(&id).join(".system_generated/swarm");
            let at = mtime_ms(&dir.join("members.json")).max(mtime_ms(&dir.join("board.jsonl")));
            if at <= 0 {
                continue;
            }
            let locked = lock_pids.contains_key(&id);
            if locked || now - at <= LIVE_WINDOW_MS {
                candidates.push((id, at, locked));
            }
        }
    }
    candidates.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)));

    let mut used = HashSet::new();
    let mut built: Vec<(Swarm, BuiltSwarmMeta)> = Vec::new();
    for (id, _, _) in candidates.into_iter().take(MAX_CANDIDATES) {
        let mut local_used = HashSet::new();
        let Some((swarm, meta)) =
            build_swarm_with_meta(&id, &brain_dir, now, &lock_pids, &mut cache, &mut local_used)
        else {
            continue;
        };
        if !is_swarm_live(&swarm, &meta, now) {
            continue;
        }
        used.extend(local_used);
        built.push((swarm, meta));
    }

    let rank_score = |s: &Swarm, meta: &BuiltSwarmMeta| -> i32 {
        (if s.counts.working > 0 { 8 } else { 0 })
            + (if meta.any_working { 4 } else { 0 })
            + (if s.session_pid.is_some() { 2 } else { 0 })
            + (if s.counts.review > 0 || s.counts.error > 0 { 1 } else { 0 })
    };
    built.sort_by(|a, b| {
        rank_score(&b.0, &b.1)
            .cmp(&rank_score(&a.0, &a.1))
            .then_with(|| b.0.last_activity_at.unwrap_or(0).cmp(&a.0.last_activity_at.unwrap_or(0)))
    });

    let kept: Vec<Swarm> = built.into_iter().take(MAX_SWARMS).map(|(s, _)| s).collect();
    let keep_ids: HashSet<&str> = kept.iter().map(|s| s.id.as_str()).collect();
    cache.boards.retain(|k, _| keep_ids.contains(k.as_str()));
    cache.transcripts.retain(|k, _| used.contains(k));

    let live: Vec<Swarm> = kept.iter().take(SHOWN_SWARMS).cloned().collect();
    let more: Vec<SwarmBrief> = kept
        .iter()
        .skip(SHOWN_SWARMS)
        .map(|s| SwarmBrief { title: s.title.clone(), working: s.counts.working })
        .collect();
    let out_cache = serde_json::to_string(&cache).unwrap_or_else(|_| "{}".into());

    (SwarmBoardState { live, more }, out_cache)
}

/// `collectSwarms`: returns the board state and persists `swarm-board-cache.json`
/// (only when changed) via `util::write_private_state_file` (0600 atomic).
pub fn collect_swarms(ctx: &CollectContext) -> SwarmBoardState {
    let cache_path = ctx.state_dir.join(SWARM_CACHE_FILE);
    let prev_cache = util::read_bounded(&cache_path, 4 * 1024 * 1024);
    let agy_pids: Vec<i32> = ctx
        .procs
        .procs
        .values()
        .filter(|p| p.comm.is_empty() || p.comm == "agy" || p.comm == "antigravity")
        .map(|p| p.pid)
        .collect();
    let (swarms, new_cache) =
        collect_swarms_with_opts(&ctx.agy_dir, ctx.now, Some(&agy_pids), prev_cache.as_deref());
    if prev_cache.as_deref() != Some(new_cache.as_str()) {
        let _ = util::write_private_state_file(&ctx.state_dir, SWARM_CACHE_FILE, &new_cache);
    }
    swarms
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::time::{Duration, SystemTime};

    fn planner(calls: Value, extra: Option<(&str, Value)>) -> String {
        let mut obj = json!({"type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": calls});
        if let Some((k, v)) = extra {
            obj[k] = v;
        }
        obj.to_string()
    }

    fn generic(status: &str, content: &str) -> String {
        json!({"type": "GENERIC", "status": status, "content": content}).to_string()
    }

    fn set_mtime_ago(path: &Path, ago: Duration) {
        let t = SystemTime::now().checked_sub(ago).unwrap();
        let f = OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(t).unwrap();
    }

    // 1–4: turnEnded + UI-only SYSTEM_SDK cards
    #[test]
    fn turn_ended_rules_and_ui_only_system_sdk() {
        assert!(turn_ended(&[planner(json!([]), Some(("content", json!("All done."))))]));

        let wait = json!([{"name": "swarm_wait", "args": {}}]);
        assert!(turn_ended(&[planner(wait.clone(), None), generic("DONE", "")]));
        assert!(!turn_ended(&[planner(wait.clone(), None), generic("ERROR", "")]));
        assert!(!turn_ended(&[planner(wait.clone(), None)]));

        assert!(!turn_ended(&[
            planner(json!([]), None),
            json!({"type": "SYSTEM_MESSAGE", "content": "x"}).to_string()
        ]));
        assert!(!turn_ended(&[planner(json!([]), None), "{torn".into()]));

        let ui_card = json!({"type": "SYSTEM_MESSAGE", "source": "SYSTEM_SDK", "status": "DONE", "content": ""});
        assert!(is_ui_only_system_message(&ui_card));
        assert!(turn_ended(&[
            planner(json!([]), Some(("content", json!("All done.")))),
            ui_card.to_string()
        ]));
        assert!(turn_ended(&[
            planner(json!([{"name": "swarm_wait"}]), None),
            generic("DONE", ""),
            ui_card.to_string()
        ]));
        let s = summarize_lines(&[
            planner(json!([{"name": "edit_file", "args": {"Path": "\"/a/b/c.ts\""}}]), None),
            generic("DONE", ""),
            planner(json!([]), None),
            ui_card.to_string(),
        ]);
        assert!(s.idle);
        assert_eq!(s.last_type, "PLANNER_RESPONSE");
    }

    // 5–6: backgroundCommands
    #[test]
    fn background_commands_tracks_non_daemon_and_clears_stopped() {
        let lines = vec![
            json!({
                "type": "PLANNER_RESPONSE",
                "step_index": "10",
                "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"python train.py\"", "toolSummary": "\"Train the model\""}}]
            })
            .to_string(),
            json!({
                "type": "GENERIC",
                "step_index": "11",
                "status": "RUNNING",
                "content": "Tool is running as a background task with task id: conv/task-11\n"
            })
            .to_string(),
            planner(json!([]), Some(("step_index", json!("12")))),
        ];
        assert_eq!(
            background_commands(&lines),
            vec![("conv/task-11".into(), "Train the model".into())]
        );

        let stopped = vec![
            json!({
                "type": "PLANNER_RESPONSE",
                "step_index": "1",
                "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"srv\"", "IsDaemon": "\"true\""}}]
            })
            .to_string(),
            json!({"type": "GENERIC", "step_index": "2", "status": "RUNNING", "content": "background task with task id: c/task-2"}).to_string(),
            json!({
                "type": "PLANNER_RESPONSE",
                "step_index": "3",
                "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"x\""}}]
            })
            .to_string(),
            json!({"type": "GENERIC", "step_index": "4", "status": "RUNNING", "content": "background task with task id: c/task-4"}).to_string(),
            json!({"type": "SYSTEM_MESSAGE", "content": "[Message] sender=c/task-4 content=Task id \"c/task-4\" finished"}).to_string(),
        ];
        assert!(background_commands(&stopped).is_empty());
    }

    // 7–9: summarizeLines + describeToolCall
    #[test]
    fn summarize_lines_and_describe_tool_call() {
        let s = summarize_lines(&[
            json!({"type": "USER_INPUT"}).to_string(),
            planner(json!([{"name": "edit_file", "args": {"Path": "\"/a/b/train.py\""}}]), None),
            generic("DONE", ""),
            planner(json!([]), Some(("content", json!("done")))),
        ]);
        assert!(s.idle);
        assert_eq!(s.activity, "Edit train.py");
        assert!(s.bg.is_empty());

        let err = summarize_lines(&[
            planner(json!([{"name": "x"}]), None),
            json!({"type": "ERROR_MESSAGE", "error": "boom"}).to_string(),
        ]);
        assert_eq!(err.last_type, "ERROR_MESSAGE");
        assert!(!err.idle);

        assert_eq!(describe_tool_call(&json!({"name": "swarm_wait"})), "Waiting for posts");
        assert_eq!(
            describe_tool_call(&json!({"name": "run_command", "args": {"toolSummary": "\"Run **unit** tests\""}})),
            "Run unit tests"
        );
    }

    // 10–12: runStateOf, workerState, isDonePost
    #[test]
    fn state_rules_match_hive() {
        assert_eq!(run_state_of(&json!({"killed": true}), Some(false)), RunState::Killed);
        assert_eq!(run_state_of(&json!({"phase": "KILLED"}), None), RunState::Killed);
        assert_eq!(run_state_of(&json!({}), Some(true)), RunState::Waiting);
        assert_eq!(run_state_of(&json!({}), Some(false)), RunState::Working);
        assert_eq!(run_state_of(&json!({"wake_mode": "working"}), None), RunState::Waiting);

        assert_eq!(worker_state(RunState::Killed, None, false, false, false), MemberState::Done);
        assert_eq!(worker_state(RunState::Working, Some("x"), false, false, false), MemberState::Working);
        assert_eq!(worker_state(RunState::Waiting, Some("@coordinator **[done]** shipped"), false, false, false), MemberState::Done);
        assert_eq!(worker_state(RunState::Waiting, Some("@coordinator [ready] please verify"), false, false, false), MemberState::Review);
        assert_eq!(worker_state(RunState::Waiting, None, false, false, false), MemberState::Queued);
        assert_eq!(worker_state(RunState::Waiting, Some("x"), true, false, false), MemberState::Error);
        assert_eq!(worker_state(RunState::Waiting, Some("x"), false, true, false), MemberState::Done);

        assert!(is_done_post("@a @b, [done] x"));
        assert!(is_done_post("`[DONE]` x"));
        assert!(!is_done_post("not [done]"));
    }

    // 13–17: text cleaning & planThreads
    #[test]
    fn text_cleaning_and_plan_threads() {
        let c = clean_post(
            "@coordinator @verifier **[Ready]** *(from **Claude** via `claude-sub`)*: Built `/home/x/quant/sandbox/exp/run.py` fine. Next part.",
            160,
            true,
        );
        assert_eq!(c.to, vec!["coordinator", "verifier"]);
        assert_eq!(c.tag, "ready");
        assert_eq!(c.text, "Built …/exp/run.py fine.");

        assert_eq!(clean_post(&"x".repeat(500), 160, true).text.chars().count(), 160);
        assert_eq!(shorten_paths("see /tmp/a and ~/quant/x/y/z.md"), "see /tmp/a and …/y/z.md");
        assert_eq!(
            brief_of("@psps-decoder You are `psps-decoder`, the decoder. More.", "psps-decoder"),
            "Decoder"
        );

        let p = plan_threads(Some(&json!({
            "title": "W",
            "goal": "G",
            "groups": [
                {"name": "A", "owner": "x", "summary": "Do A"},
                {"name": "B", "owner": "y", "summary": "Do B"}
            ]
        })));
        assert_eq!(p.title, "W");
        assert_eq!(p.goal, "G");
        assert_eq!(p.threads.len(), 2);
        assert_eq!(p.threads[0].title, "A");
        assert_eq!(p.threads[0].tasks, vec!["x"]);
        assert_eq!(p.tasks.get("x").map(String::as_str), Some("Do A"));
        assert_eq!(p.tasks.get("y").map(String::as_str), Some("Do B"));
    }

    // 18–19: syncBoard incremental & replaced inode
    #[test]
    fn sync_board_incremental_torn_line_and_replace() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("board.jsonl");
        std::fs::write(
            &p,
            json!({"seq": 1, "agent": "coordinator", "kind": "brief", "text": "@w1 You are w1, build it.", "time": "2026-12-08 10:00:00"}).to_string()
                + "\n",
        )
        .unwrap();
        let c = sync_board(&p, None, "coordinator");
        assert_eq!(c.head, 1);
        assert!(c.brief_by_agent["w1"].brief);
        let off = c.offset;

        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        write!(
            f,
            "{}\n{{\"seq\":3,\"agent\":\"w1\"",
            json!({"seq": 2, "agent": "w1", "text": "[done] built", "time": "2026-12-08 10:05:00"})
        )
        .unwrap();
        drop(f);

        let rt: BoardCache = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        let c = sync_board(&p, Some(rt), "coordinator");
        assert!(c.offset > off);
        assert_eq!(c.head, 2);
        assert_eq!(c.last_by_agent["w1"].text, "[done] built");

        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        writeln!(f, ",\"text\":\"more\",\"time\":\"2026-12-08 10:06:00\"}}").unwrap();
        drop(f);
        let c = sync_board(&p, Some(c), "coordinator");
        assert_eq!(c.head, 3);
        let seqs: Vec<u64> = c.recent.iter().map(|r| r.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3]);

        // Replaced file (new inode) restarts from 0
        let p2 = dir.path().join("board2.jsonl");
        std::fs::write(&p2, json!({"seq": 5, "agent": "a", "text": "x", "time": ""}).to_string() + "\n").unwrap();
        let c2 = sync_board(&p2, None, "coordinator");
        let p2_new = dir.path().join("board2.jsonl.new");
        std::fs::write(&p2_new, json!({"seq": 1, "agent": "b", "text": "y", "time": ""}).to_string() + "\n").unwrap();
        std::fs::rename(&p2_new, &p2).unwrap();
        let d2 = sync_board(&p2, Some(c2), "coordinator");
        assert_eq!(d2.head, 1);
        assert!(!d2.last_by_agent.contains_key("a"));
    }

    // 20–21: E2E collectSwarms + 15-min unlocked expiry
    #[test]
    fn collect_swarms_e2e_and_idle_window() {
        let dir = tempfile::tempdir().unwrap();
        let agy = dir.path().join("agy");
        let brain = agy.join("brain");
        let sid = "aaaaaaaa-0000-0000-0000-000000000001";
        let sw = brain.join(sid).join(".system_generated/swarm");
        std::fs::create_dir_all(&sw).unwrap();
        std::fs::create_dir_all(agy.join("presence")).unwrap();

        let write_conv = |cid: &str, lines: &[String]| {
            let ldir = brain.join(cid).join(".system_generated/logs");
            std::fs::create_dir_all(&ldir).unwrap();
            std::fs::write(ldir.join("transcript.jsonl"), lines.join("\n") + "\n").unwrap();
        };

        std::fs::write(
            sw.join("members.json"),
            json!({
                "title": "Roster title",
                "members": {
                    "coordinator": {"conversation_id": sid, "role": "coordinator", "phase": "RUNNING"},
                    "builder": {"conversation_id": "bbbbbbbb-1", "role": "worker", "phase": "RUNNING"},
                    "reviewer": {"conversation_id": "cccccccc-1", "role": "worker", "phase": "RUNNING"},
                    "shipper": {"conversation_id": "dddddddd-1", "role": "worker", "phase": "RUNNING"},
                    "newbie": {"conversation_id": "eeeeeeee-1", "role": "worker", "phase": "RUNNING", "wake_mode": "mentions"},
                    "oldie": {"conversation_id": "ffffffff-1", "role": "worker", "phase": "KILLED", "killed": true},
                    "monitor": {"conversation_id": "99999999-1", "role": "worker", "phase": "RUNNING"}
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            sw.join("plan.json"),
            json!({
                "goal": {"title": "Ship the thing", "line": "Build, review and ship."},
                "tasks": {"builder": "Build it", "reviewer": "Review it"},
                "threads": [
                    {"id": "t1", "title": "Make", "tasks": ["builder", "reviewer", "oldie"]},
                    {"id": "t2", "title": "Ship", "tasks": ["shipper", "newbie"]}
                ]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            sw.join("board.jsonl"),
            [
                json!({"seq": 1, "agent": "coordinator", "kind": "brief", "text": "@shipper You are `shipper`, the release driver. Go.", "time": "2026-12-08 10:00:00"}).to_string(),
                json!({"seq": 2, "agent": "reviewer", "text": "@coordinator **[ready]** Review notes at /home/u/proj/a/b/notes.md. Details follow.", "time": "2026-12-08 10:01:00"}).to_string(),
                json!({"seq": 3, "agent": "shipper", "text": "@coordinator [done] Shipped v1.", "time": "2026-12-08 10:02:00"}).to_string(),
                json!({"seq": 4, "agent": "monitor", "text": "@coordinator [stall] everyone is waiting", "time": "2026-12-08 10:03:00"}).to_string(),
            ]
            .join("\n")
                + "\n",
        )
        .unwrap();

        write_conv(sid, &[planner(json!([{"name": "swarm_wait"}]), None), generic("DONE", "")]);
        write_conv(
            "bbbbbbbb-1",
            &[planner(json!([{"name": "run_command", "args": {"toolSummary": "\"Compile the crate\""}}]), None)],
        );
        write_conv("cccccccc-1", &[planner(json!([{"name": "swarm_wait"}]), None), generic("DONE", "")]);
        write_conv("dddddddd-1", &[planner(json!([]), Some(("content", json!("Shipped."))))]);

        let now = infomarchy_core::now_ms();
        let (swarms, cache_text) = collect_swarms_with_opts(&agy, now, Some(&[]), None);
        assert_eq!(swarms.live.len(), 1);
        let s = &swarms.live[0];
        assert_eq!(s.title, "Ship the thing");
        assert_eq!(s.goal, "Build, review and ship.");
        assert!(s.stalled);
        assert_eq!(s.head, 4);

        let by: HashMap<&str, &SwarmMember> = s.members.iter().map(|m| (m.name.as_str(), m)).collect();
        assert_eq!(by["builder"].state, MemberState::Working);
        assert_eq!(by["builder"].now, "Compile the crate");
        assert_eq!(by["reviewer"].state, MemberState::Review);
        assert_eq!(by["reviewer"].tag, "ready");
        assert_eq!(by["reviewer"].now, "Review notes at …/b/notes.md.");
        assert_eq!(by["shipper"].state, MemberState::Done);
        assert_eq!(by["shipper"].task, "Release driver");
        assert_eq!(by["newbie"].state, MemberState::Queued);
        assert_eq!(by["coordinator"].state, MemberState::Waiting);
        assert!(!by.contains_key("monitor"));
        assert!(!by.contains_key("oldie"));
        assert_eq!(s.retired, vec!["oldie"]);
        assert_eq!(
            s.counts,
            SwarmCounts { tasks: 5, done: 2, working: 1, review: 1, waiting: 0, queued: 1, retired: 1, error: 0 }
        );
        assert_eq!(
            s.threads,
            vec![
                SwarmThread { id: "t1".into(), title: "Make".into(), total: 3, done: 1 },
                SwarmThread { id: "t2".into(), title: "Ship".into(), total: 2, done: 1 },
            ]
        );
        let names: Vec<&str> = s.members.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["coordinator", "builder", "reviewer", "shipper", "newbie"]);
        let pseqs: Vec<u64> = s.posts.iter().map(|p| p.seq).collect();
        assert_eq!(pseqs, vec![3, 2, 1]);
        assert_eq!(s.posts[0].agent, "shipper");
        assert_eq!(s.posts[0].to, "coordinator");
        assert_eq!(s.posts[0].tag, "done");
        assert_eq!(s.posts[0].text, "Shipped v1.");

        // Second run from persisted cache gives identical counts
        let (again, _) = collect_swarms_with_opts(&agy, now, Some(&[]), Some(&cache_text));
        assert_eq!(again.live[0].counts, s.counts);

        // 21: untouched for 20 min without lock -> not live
        set_mtime_ago(&sw.join("members.json"), Duration::from_secs(20 * 60));
        set_mtime_ago(&sw.join("board.jsonl"), Duration::from_secs(20 * 60));
        let (expired, _) = collect_swarms_with_opts(&agy, infomarchy_core::now_ms(), Some(&[]), None);
        assert!(expired.live.is_empty());
    }

    // 22–25: 50 killed workers + stale plan + unlocked finished + locked liveness + bg task log mtime
    #[test]
    fn long_running_swarms_stale_plan_and_bg_task_mtime() {
        let dir = tempfile::tempdir().unwrap();

        // 22: 50 killed + 1 active + 48h old plan.json
        let agy_big = dir.path().join("agy-big");
        let brain = agy_big.join("brain");
        let sid = "bbbbbbbb-0000-0000-0000-000000000001";
        let sw = brain.join(sid).join(".system_generated/swarm");
        std::fs::create_dir_all(&sw).unwrap();
        std::fs::create_dir_all(agy_big.join("presence")).unwrap();
        let mut members = serde_json::Map::new();
        members.insert("coordinator".into(), json!({"conversation_id": sid, "role": "coordinator", "phase": "RUNNING"}));
        let mut posts = Vec::new();
        for i in 0..50 {
            let name = format!("a-old-{i:02}");
            members.insert(name.clone(), json!({"conversation_id": format!("dead-{i}-0000"), "role": "worker", "phase": "KILLED", "killed": true}));
            posts.push(json!({"seq": i + 1, "agent": name, "text": "@coordinator [done] old", "time": "2026-12-06 10:00:00"}).to_string());
        }
        members.insert("z-active-neon".into(), json!({"conversation_id": "zzzzzzzz-1", "role": "worker", "phase": "RUNNING", "wake_mode": "working"}));
        posts.push(json!({"seq": 51, "agent": "coordinator", "kind": "brief", "text": "@z-active-neon Run the live wave.", "time": "2026-12-28 15:00:00"}).to_string());
        std::fs::write(sw.join("members.json"), json!({"title": "Wave 60 Live Title", "members": members}).to_string()).unwrap();
        std::fs::write(sw.join("plan.json"), json!({"title": "Kalshi Wave 11 Ancient Plan", "goal": "Old goal", "groups": [{"name": "Old", "owner": "a-old-00"}]}).to_string()).unwrap();
        std::fs::write(sw.join("board.jsonl"), posts.join("\n") + "\n").unwrap();
        std::fs::create_dir_all(brain.join(sid).join(".system_generated/logs")).unwrap();
        std::fs::write(
            brain.join(sid).join(".system_generated/logs/transcript.jsonl"),
            [planner(json!([{"name": "swarm_wait"}]), None), generic("DONE", "")].join("\n") + "\n",
        ).unwrap();
        std::fs::create_dir_all(brain.join("zzzzzzzz-1/.system_generated/logs")).unwrap();
        std::fs::write(
            brain.join("zzzzzzzz-1/.system_generated/logs/transcript.jsonl"),
            planner(json!([{"name": "run_command", "args": {"toolSummary": "\"Run GPU sweep\""}}]), None) + "\n",
        ).unwrap();
        set_mtime_ago(&sw.join("plan.json"), Duration::from_secs(48 * 3600));

        let (swarms, cache_text) = collect_swarms_with_opts(&agy_big, infomarchy_core::now_ms(), Some(&[]), None);
        assert_eq!(swarms.live.len(), 1);
        let s = &swarms.live[0];
        assert_eq!(s.title, "Wave 60 Live Title");
        assert!(s.threads.is_empty());
        assert_eq!(s.counts.working, 1);
        assert_eq!(s.counts.retired, 50);
        let active = s.members.iter().find(|m| m.name == "z-active-neon").unwrap();
        assert_eq!(active.state, MemberState::Working);
        assert_eq!(active.now, "Run GPU sweep");
        let parsed_cache: SwarmCache = serde_json::from_str(&cache_text).unwrap();
        assert!(!parsed_cache.boards[sid].last_by_agent.contains_key("a-old-00"));

        // 23: unlocked finished swarm touched on close is NOT live
        let agy_dead = dir.path().join("agy-dead");
        let dsid = "cccccccc-0000-0000-0000-000000000001";
        let dsw = agy_dead.join("brain").join(dsid).join(".system_generated/swarm");
        std::fs::create_dir_all(&dsw).unwrap();
        std::fs::create_dir_all(agy_dead.join("presence")).unwrap();
        std::fs::write(dsw.join("members.json"), json!({
            "title": "Old Finished Wave",
            "members": {
                "coordinator": {"conversation_id": dsid, "role": "coordinator", "phase": "RUNNING"},
                "w1": {"conversation_id": "w1dead00-1", "role": "worker", "phase": "KILLED", "killed": true}
            }
        }).to_string()).unwrap();
        std::fs::write(
            dsw.join("board.jsonl"),
            json!({"seq": 1, "agent": "w1", "text": "@coordinator [done] finished yesterday", "time": "2026-12-27 10:00:00"}).to_string() + "\n",
        ).unwrap();
        std::fs::create_dir_all(agy_dead.join("brain").join(dsid).join(".system_generated/logs")).unwrap();
        std::fs::write(
            agy_dead.join("brain").join(dsid).join(".system_generated/logs/transcript.jsonl"),
            planner(json!([]), Some(("content", json!("Closed.")))) + "\n",
        ).unwrap();
        set_mtime_ago(&dsw.join("board.jsonl"), Duration::from_secs(25 * 3600));
        let (dead_res, dead_cache) = collect_swarms_with_opts(&agy_dead, infomarchy_core::now_ms(), Some(&[]), None);
        assert!(dead_res.live.is_empty());
        let dc: SwarmCache = serde_json::from_str(&dead_cache).unwrap();
        assert!(dc.boards.is_empty());

        // 24: isSwarmLive locked finished after 30m -> false; anyWorking -> true
        let now = infomarchy_core::now_ms();
        let stale = now - 45 * 60_000;
        let sw_locked = Swarm { session_pid: Some(1234), head: 10, ..Default::default() };
        assert!(!is_swarm_live(
            &sw_locked,
            &BuiltSwarmMeta {
                any_working: false,
                closed: false,
                all_done: true,
                board_mtime: stale,
                members_mtime: now,
                last_post_at: stale,
                latest_member_active_at: now,
            },
            now
        ));
        assert!(is_swarm_live(
            &sw_locked,
            &BuiltSwarmMeta {
                any_working: true,
                closed: false,
                all_done: false,
                board_mtime: stale,
                members_mtime: stale,
                last_post_at: stale,
                latest_member_active_at: stale,
            },
            now
        ));

        // 25: background task log mtime keeps activeAt fresh
        let agy_bg = dir.path().join("agy-bg");
        let bsid = "dddddddd-0000-0000-0000-000000000001";
        let wconv = "eeeeeeee-0000-0000-0000-000000000002";
        let bsw = agy_bg.join("brain").join(bsid).join(".system_generated/swarm");
        std::fs::create_dir_all(&bsw).unwrap();
        std::fs::create_dir_all(agy_bg.join("presence")).unwrap();
        std::fs::create_dir_all(agy_bg.join("brain").join(bsid).join(".system_generated/logs")).unwrap();
        std::fs::create_dir_all(agy_bg.join("brain").join(wconv).join(".system_generated/logs")).unwrap();
        std::fs::create_dir_all(agy_bg.join("brain").join(wconv).join(".system_generated/tasks")).unwrap();
        std::fs::write(bsw.join("members.json"), json!({
            "title": "BG Live",
            "members": {
                "coordinator": {"conversation_id": bsid, "role": "coordinator", "phase": "RUNNING"},
                "runner": {"conversation_id": wconv, "role": "worker", "phase": "RUNNING"}
            }
        }).to_string()).unwrap();
        std::fs::write(
            bsw.join("board.jsonl"),
            json!({"seq": 1, "agent": "coordinator", "kind": "brief", "text": "@runner Run long job.", "time": "2026-12-28 15:00:00"}).to_string() + "\n",
        ).unwrap();
        std::fs::write(
            agy_bg.join("brain").join(bsid).join(".system_generated/logs/transcript.jsonl"),
            [planner(json!([{"name": "swarm_wait"}]), None), generic("DONE", "")].join("\n") + "\n",
        ).unwrap();
        let tr_path = agy_bg.join("brain").join(wconv).join(".system_generated/logs/transcript.jsonl");
        std::fs::write(
            &tr_path,
            [
                json!({"type": "PLANNER_RESPONSE", "step_index": "10", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"claude-api\"", "toolSummary": "\"Run Opus lane\""}}]}).to_string(),
                json!({"type": "GENERIC", "step_index": "11", "status": "RUNNING", "content": format!("Tool is running as a background task with task id: {wconv}/task-12\n")}).to_string(),
                planner(json!([{"name": "swarm_wait"}]), Some(("step_index", json!("12")))),
                json!({"type": "GENERIC", "status": "DONE", "content": "", "step_index": "13"}).to_string(),
            ].join("\n") + "\n",
        ).unwrap();
        set_mtime_ago(&tr_path, Duration::from_secs(8 * 60));
        let mut lf = File::create(agy_bg.join("brain").join(wconv).join(".system_generated/tasks/task-12.log")).unwrap();
        writeln!(lf, "progress line").unwrap();
        drop(lf);

        let now2 = infomarchy_core::now_ms();
        let (bg_res, _) = collect_swarms_with_opts(&agy_bg, now2, Some(&[]), None);
        assert_eq!(bg_res.live.len(), 1);
        let runner = bg_res.live[0].members.iter().find(|m| m.name == "runner").unwrap();
        assert_eq!(runner.state, MemberState::Working);
        assert_eq!(runner.now, "Run Opus lane");
        assert!(now2 - runner.active_at.unwrap() < 10_000);
    }

    #[test]
    fn undelivered_stop_notice_and_manage_task_kill_and_more_overflow() {
        let dir = tempfile::tempdir().unwrap();
        // manage_task kill clears matching background task
        let killed_lines = vec![
            json!({
                "type": "PLANNER_RESPONSE",
                "step_index": "1",
                "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"long\"", "toolSummary": "\"Long job\""}}]
            })
            .to_string(),
            json!({"type": "GENERIC", "step_index": "2", "status": "RUNNING", "content": "background task with task id: conv/task-2"}).to_string(),
            json!({
                "type": "PLANNER_RESPONSE",
                "step_index": "3",
                "tool_calls": [{"name": "manage_task", "args": {"Action": "\"kill\"", "TaskId": "\"task-2\""}}]
            })
            .to_string(),
            json!({"type": "GENERIC", "step_index": "4", "status": "DONE", "content": "killed"}).to_string(),
        ];
        assert!(background_commands(&killed_lines).is_empty());

        // active_background_commands drops task whose end notice sits in messages/undelivered/
        let conv = dir.path().join("conv");
        let msg_dir = conv.join(".system_generated/messages");
        std::fs::create_dir_all(msg_dir.join("undelivered")).unwrap();
        std::fs::write(msg_dir.join("undelivered/m1"), "").unwrap();
        std::fs::write(
            msg_dir.join("m1.json"),
            json!({"sender": "conv/task-9", "content": "Task id \"conv/task-9\" finished"}).to_string(),
        )
        .unwrap();
        let active = active_background_commands(
            &conv,
            &[
                ("conv/task-9".into(), "Done job".into()),
                ("conv/task-10".into(), "Still running".into()),
            ],
        );
        assert_eq!(active, vec![("conv/task-10".into(), "Still running".into())]);

        // Thinking heading fallback & peer-question blocked state
        let th = summarize_lines(&[planner(
            json!([]),
            Some(("thinking", json!("some notes\n**Checking schema**\nmore text"))),
        )]);
        assert_eq!(th.activity, "Checking schema");
        assert_eq!(
            describe_tool_call(&json!({"name": "code_search", "args": {"Query": "\"SwarmBoard\""}})),
            "Search SwarmBoard"
        );
        assert_eq!(
            describe_tool_call(&json!({"name": "swarm", "args": {"action": "\"add\"", "name": "\"helper\""}})),
            "swarm add helper"
        );
        assert_eq!(worker_state(RunState::Waiting, Some("@peer could you check?"), false, false, true), MemberState::Waiting);

        // 5 live swarms -> live has 2, more has 2 (MAX_SWARMS=4, SHOWN_SWARMS=2)
        let agy = dir.path().join("agy-multi");
        std::fs::create_dir_all(agy.join("presence")).unwrap();
        for i in 1..=5 {
            let sid = format!("11111111-0000-0000-0000-00000000000{i}");
            let sw = agy.join("brain").join(&sid).join(".system_generated/swarm");
            std::fs::create_dir_all(&sw).unwrap();
            std::fs::write(
                sw.join("members.json"),
                json!({
                    "title": format!("Swarm {i}"),
                    "members": {
                        "coordinator": {"conversation_id": sid, "role": "coordinator", "phase": "RUNNING"},
                        "w": {"conversation_id": format!("22222222-0000-0000-0000-00000000000{i}"), "role": "worker", "phase": "RUNNING"}
                    }
                })
                .to_string(),
            )
            .unwrap();
            std::fs::write(
                sw.join("board.jsonl"),
                json!({"seq": 1, "agent": "coordinator", "text": "@w go", "time": "2026-12-28 15:00:00"}).to_string() + "\n",
            )
            .unwrap();
        }
        let (state, _) = collect_swarms_with_opts(&agy, infomarchy_core::now_ms(), Some(&[]), None);
        assert_eq!(state.live.len(), SHOWN_SWARMS);
        assert_eq!(state.more.len(), MAX_SWARMS - SHOWN_SWARMS);
    }

    // P0-1: em-dash & multi-byte UTF-8 after @mention must NEVER panic
    #[test]
    fn brief_of_and_clean_post_handle_multibyte_utf8_without_panicking() {
        assert_eq!(brief_of("@w1 — build the thing.", "w1"), "— build the thing");
        assert_eq!(brief_of("@w1 w1 — build the thing.", "w1"), "Build the thing");
        assert_eq!(brief_of("@w1 `w1`—build the thing.", "w1"), "Build the thing");
        assert_eq!(brief_of("@w1 w1 —日本語テスト", "w1"), "日本語テスト");
        assert_eq!(brief_of("@w1 😀 emoji brief", "w1"), "😀 emoji brief");
        assert_eq!(brief_of("@w1 w1 is the builder.", "w1"), "Builder");
        assert_eq!(brief_of("@ab — short name em-dash", "ab"), "— short name em-dash");
        assert_eq!(brief_of("@ab ab — short name em-dash", "ab"), "Short name em-dash");

        let c = clean_post("@coordinator — [done] 日本語 — shipped.", 160, true);
        assert_eq!(c.to, vec!["coordinator"]);
        assert_eq!(c.tag, "done");
        assert_eq!(c.text, "日本語 — shipped.");

        // E2E board with em-dash brief post
        let dir = tempfile::tempdir().unwrap();
        let agy = dir.path().join("agy-utf8");
        let sid = "aaaaaaaa-1111-2222-3333-444444444444";
        let sw = agy.join("brain").join(sid).join(".system_generated/swarm");
        std::fs::create_dir_all(&sw).unwrap();
        std::fs::create_dir_all(agy.join("presence")).unwrap();
        std::fs::write(
            sw.join("members.json"),
            json!({
                "title": "UTF-8 Swarm",
                "members": {
                    "coordinator": {"conversation_id": sid, "role": "coordinator", "phase": "RUNNING"},
                    "w1": {"conversation_id": "bbbbbbbb-1111", "role": "worker", "phase": "RUNNING"}
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            sw.join("board.jsonl"),
            json!({"seq": 1, "agent": "coordinator", "kind": "brief", "text": "@w1 — handle em-dash safely.", "time": "2026-12-28 15:00:00"}).to_string() + "\n",
        )
        .unwrap();
        let (res, _) = collect_swarms_with_opts(&agy, infomarchy_core::now_ms(), Some(&[]), None);
        assert_eq!(res.live.len(), 1);
        let w1 = res.live[0].members.iter().find(|m| m.name == "w1").unwrap();
        assert_eq!(w1.task, "— handle em-dash safely");
    }

    // P2: O_NOFOLLOW rejects symlinked swarm files
    #[test]
    fn nofollow_rejects_symlinks_in_swarm_reads() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.json");
        std::fs::write(&real, "{\"ok\":true}\n").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(read_json_bounded(&real, 4096).is_some());
        assert!(read_json_bounded(&link, 4096).is_none());
        assert!(read_tail_lines(&real, 4096).is_some());
        assert!(read_tail_lines(&link, 4096).is_none());
        assert_eq!(mtime_ms(&link), 0);
    }
}
