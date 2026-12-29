//! Provider detection from argv (`providerOf`, `backgroundDaemonKind`,
//! `commandModel`), session-id discovery per provider (`processSessionIds`,
//! open-fd inspection), Claude daemon registry (`claude agents --json`),
//! Hermes active session leases, Grok Bot roster expansion, and credential-
//! redacted session presentation (`sessionPresentation`).
//! Headless detection lives in `data::headless_lanes::is_headless_agent`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use infomarchy_core::providers::{GrokBotEntry, GrokBotState};
use infomarchy_core::redact::{redact_credentials, safe_prompt, truncate_chars, ui_string};
use infomarchy_core::session::WindowRef;
use infomarchy_core::AiSession;
use regex::Regex;

use crate::proc_table::ProcTable;
use crate::sessions::procfs::{
    MAX_COLLECTION_ITEMS, child_pids, env_value, open_fd_targets, parse_json_bounded,
    plausible_timestamp, read_regular_file_limited, which,
};
use crate::sessions::windows::HyprClient;
use crate::util;

const MAX_GROK_BOT_CARDS: usize = 12;

static INTERPRETERS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|/)(node|nodejs|bun|deno|python[0-9.]*|uv|npx|bunx|sh|bash|zsh|fish|env)$")
        .expect("static regex")
});

static PYTHON_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)(python[0-9.]*)$").expect("static regex"));
static HERMES_MOD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)hermes_cli\.main$").expect("static regex"));
static HERMES_DAEMON_SUB_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(gateway|proxy|cron|send|webhook|slack|whatsapp|whatsapp-cloud|peer|sync|logs|dashboard|serve|desktop|mcp|peers)$")
        .expect("static regex")
});
static GROK_BOT_EXCLUDE_TYPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s--type=").expect("static regex"));
static GROK_BOT_EXCLUDE_JS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\.(c|m)?js(\s|$)").expect("static regex"));
static BG_PTY_HOST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)claude bg-pty-host$").expect("static regex"));
static CLAUDE_BIN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)claude$").expect("static regex"));
static CLEAN_SESSION_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]{7,127}$").expect("static regex"));

static FD_CODEX_LOCK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/thread-writer-locks/([^/]+)\.lock$").expect("static regex"));
static FD_CODEX_ROLLOUT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)/rollout-[^/]*-([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\.jsonl$")
        .expect("static regex")
});
static FD_CLAUDE_JSONL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\.jsonl$")
        .expect("static regex")
});
static FD_GROK_SESSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)/sessions/[^/]+/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})/[^/]+$")
        .expect("static regex")
});
static FD_PI_SESSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"/\.pi/agent/sessions/[^/]+/[^/]*_([0-9A-Za-z][0-9A-Za-z_-]{7,127})\.jsonl$")
        .expect("static regex")
});

static ASSIGNED_CRED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(--(?:api[-_]?key|access[-_]?token|auth[-_]?token|token|password|passwd|secret))=")
        .expect("static regex")
});
static BARE_CRED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^--(?:api[-_]?key|access[-_]?token|auth[-_]?token|token|password|passwd|secret)$")
        .expect("static regex")
});

static FENCED_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"```[\s\S]*?(?:```|$)").expect("static regex"));
static MARKDOWN_STRIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[*_`#>]+").expect("static regex"));
static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("static regex"));

const CURSOR_SERVICE_COMMANDS: &[&str] = &[
    "mcp",
    "plugin",
    "login",
    "logout",
    "update",
    "status",
    "whoami",
    "models",
    "bedrock",
    "about",
    "create-chat",
    "generate-rule",
    "rule",
    "install-shell-integration",
    "uninstall-shell-integration",
];

static PROVIDER_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        ("claude", r"(^|/)claude(\.js|\.mjs|\.cjs)?$"),
        ("kimi", r"(^|/)kimi(\.js|\.mjs)?$"),
        ("codex", r"(^|/)codex(\.js|\.mjs)?$"),
        ("grok", r"(^|/)grok(\.js|\.mjs)?$"),
        ("grok-bot", r"(^|/)grok-bot(\s|$)"),
        ("gemini", r"(^|/)gemini(\.js|\.mjs)?$"),
        ("hermes", r"(^|/)(hermes|hermes_cli\.main)(\.js|\.mjs|\.py)?$"),
        ("muse", r"(^|/)muse$"),
        ("antigravity", r"(^|/)(antigravity|agy)$"),
        ("pi", r"(^|/)pi$"),
        ("cursor", r"(^|/)cursor-agent$"),
        ("opencode", r"(^|/)opencode$"),
        ("aider", r"(^|/)aider$"),
        ("copilot", r"(^|/)copilot$"),
        ("ollama", r"(^|/)ollama$"),
    ]
    .into_iter()
    .map(|(name, pat)| (name, Regex::new(pat).expect("static provider regex")))
    .collect()
});

/// Provider id for a process argv, or `None` if it is not a desk agent session.
pub fn provider_of(cmd: &[String]) -> Option<&'static str> {
    let head = cmd.first().map(String::as_str).unwrap_or("");
    if head.is_empty() {
        return None;
    }
    let candidates = if INTERPRETERS_RE.is_match(head) {
        &cmd[..cmd.len().min(3)]
    } else {
        &cmd[..1]
    };

    for arg in candidates {
        for &(name, ref re) in PROVIDER_PATTERNS.iter() {
            if !re.is_match(arg) {
                continue;
            }
            match name {
                "ollama" if !matches!(cmd.get(1).map(String::as_str), Some("run" | "runner")) => {
                    return None;
                }
                "codex" if cmd.iter().any(|a| a == "app-server" || a == "mcp-server") => {
                    return None;
                }
                "claude"
                    if cmd.get(1).map(String::as_str) == Some("daemon")
                        || cmd.iter().any(|a| a.contains("claude-directsdk-")) =>
                {
                    return None;
                }
                "hermes"
                    if PYTHON_RE.is_match(head)
                        && cmd.get(1).map(String::as_str) == Some("-m")
                        && HERMES_MOD_RE.is_match(cmd.get(2).map(String::as_str).unwrap_or(""))
                        && cmd
                            .get(3)
                            .is_some_and(|sub| HERMES_DAEMON_SUB_RE.is_match(sub)) =>
                {
                    return None;
                }
                "grok-bot" => {
                    let line = cmd.join(" ");
                    if GROK_BOT_EXCLUDE_TYPE_RE.is_match(&line)
                        || GROK_BOT_EXCLUDE_JS_RE.is_match(&line)
                    {
                        return None;
                    }
                }
                "opencode"
                    if cmd
                        .iter()
                        .any(|a| matches!(a.as_str(), "serve" | "web" | "acp" | "mcp" | "github")) =>
                {
                    return None;
                }
                "cursor" if cmd.iter().any(|a| CURSOR_SERVICE_COMMANDS.contains(&a.as_str())) => {
                    return None;
                }
                "antigravity"
                    if cmd
                        .iter()
                        .any(|a| a == "remote-control" || a == "mic-serve") =>
                {
                    return None;
                }
                _ => {}
            }
            return Some(name);
        }
    }
    None
}

/// `"claude"` for `claude bg-pty-host` daemons, else `""`.
pub fn background_daemon_kind(cmd: &[String]) -> &'static str {
    let head = cmd.first().map(String::as_str).unwrap_or("");
    if BG_PTY_HOST_RE.is_match(head)
        || (CLAUDE_BIN_RE.is_match(head) && cmd.get(1).map(String::as_str) == Some("bg-pty-host"))
    {
        "claude"
    } else {
        ""
    }
}

/// True when a `cursor-agent` invocation is Cursor IDE's self-hosted worker.
pub fn cursor_is_worker(cmd: &[String], env: &[(String, String)]) -> bool {
    if cmd.iter().any(|a| a == "worker") {
        return true;
    }
    env_value(env, "CURSOR_AGENT_WORKER_EXTENSION") == "1"
}

/// Model named on the command line (`--model x`, `-m x`, `--model=x`).
pub fn command_model(cmd: &[String]) -> Option<String> {
    for (i, arg) in cmd.iter().enumerate() {
        if (arg == "--model" || arg == "-m")
            && let Some(next) = cmd.get(i + 1)
            && !next.is_empty()
        {
            return Some(ui_string(next, 96));
        }
        if let Some(rest) = arg.strip_prefix("--model=")
            && !rest.is_empty()
        {
            return Some(ui_string(rest, 96));
        }
    }
    None
}

/// Validate and normalize a session identifier (`^[A-Za-z0-9][A-Za-z0-9_-]{7,127}$`).
pub fn clean_session_id(value: &str) -> String {
    let id = value.trim();
    if CLEAN_SESSION_ID_RE.is_match(id) {
        id.to_owned()
    } else {
        String::new()
    }
}

/// Extract a JSON string field (rejecting non-strings like objects/numbers), bounded by `ui_string`.
pub(crate) fn json_ui_str(val: Option<&serde_json::Value>, limit: usize) -> String {
    match val {
        Some(serde_json::Value::String(s)) => ui_string(s, limit),
        Some(serde_json::Value::Number(n)) => ui_string(&n.to_string(), limit),
        Some(serde_json::Value::Bool(b)) => ui_string(&b.to_string(), limit),
        _ => String::new(),
    }
}

/// Extract a clean session id from an optional JSON value (strings only).
pub(crate) fn json_clean_session_id(val: Option<&serde_json::Value>) -> String {
    match val {
        Some(serde_json::Value::String(s)) => clean_session_id(s),
        _ => String::new(),
    }
}

/// Extract a provider's session id from whitelisted env pairs or argv flags.
pub fn session_id_from(provider: &str, cmd: &[String], env: &[(String, String)]) -> String {
    let env_keys: &[&str] = match provider {
        "claude" => &["CLAUDE_SESSION_ID"],
        "codex" => &["CODEX_SESSION_ID", "CODEX_THREAD_ID"],
        "grok" => &["GROK_SESSION_ID"],
        "gemini" => &["GEMINI_SESSION_ID"],
        "opencode" => &["OPENCODE_SESSION_ID"],
        "pi" => &["PI_SESSION_ID"],
        _ => &[],
    };
    for &key in env_keys {
        let id = clean_session_id(env_value(env, key));
        if !id.is_empty() {
            return id;
        }
    }
    for i in 0..cmd.len().saturating_sub(1) {
        let flag = cmd[i].as_str();
        let is_session_flag = matches!(flag, "--resume" | "--session" | "--session-id" | "--thread-id")
            || (provider == "opencode" && flag == "-s");
        if !is_session_flag {
            continue;
        }
        let id = clean_session_id(&cmd[i + 1]);
        if !id.is_empty() {
            return id;
        }
    }
    String::new()
}

/// Inspect `/proc/<pid>/fd/*` symlink targets for provider lock/transcript session ids.
pub fn open_session_ids(pid: i32, provider: &str, proc_root: &Path) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for target in open_fd_targets(pid, proc_root) {
        let matched = match provider {
            "codex" => FD_CODEX_LOCK_RE
                .captures(&target)
                .or_else(|| FD_CODEX_ROLLOUT_RE.captures(&target)),
            "claude" => FD_CLAUDE_JSONL_RE.captures(&target),
            "grok" => FD_GROK_SESSION_RE.captures(&target),
            "pi" => FD_PI_SESSION_RE.captures(&target),
            _ => None,
        };
        if let Some(cap) = matched.and_then(|c| c.get(1)) {
            let id = clean_session_id(cap.as_str());
            if !id.is_empty() && seen.insert(id.clone()) {
                out.push(id);
            }
        }
    }
    out
}

/// Collect exact session ids for an agent tree: root uses whitelisted `env` + argv + open fds;
/// descendants NEVER read environ — only argv + open fds.
pub fn process_session_ids(
    pid: i32,
    provider: &str,
    cmd: &[String],
    env: &[(String, String)],
    procs: &ProcTable,
    proc_root: &Path,
) -> Vec<String> {
    let mut seen_ids = HashSet::new();
    let mut ids = Vec::new();
    let mut push_id = |id: String| {
        if !id.is_empty() && seen_ids.insert(id.clone()) {
            ids.push(id);
        }
    };

    push_id(session_id_from(provider, cmd, env));
    for id in open_session_ids(pid, provider, proc_root) {
        push_id(id);
    }

    // Descendants: argv + open fds ONLY (never read descendant environ).
    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    visited.insert(pid);
    for c in direct_children(pid, procs, proc_root) {
        queue.push_back(c);
    }
    while let Some(child) = queue.pop_front() {
        if child <= 0 || !visited.insert(child) {
            continue;
        }
        let child_cmd = procs.get(child).map(|p| p.cmd.as_slice()).unwrap_or(&[]);
        push_id(session_id_from(provider, child_cmd, &[]));
        for id in open_session_ids(child, provider, proc_root) {
            push_id(id);
        }
        for next in direct_children(child, procs, proc_root) {
            if !visited.contains(&next) {
                queue.push_back(next);
            }
        }
    }
    ids
}

pub(crate) fn direct_children(pid: i32, procs: &ProcTable, proc_root: &Path) -> Vec<i32> {
    let mut out = child_pids(pid, proc_root);
    if let Some(table_kids) = procs.children.get(&pid) {
        for &k in table_kids {
            if k > 0 && !out.contains(&k) {
                out.push(k);
            }
        }
    }
    out
}

/// One row from `claude agents --json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeAgent {
    pub pid: i32,
    pub session_id: String,
    pub job_id: String,
    pub kind: String,
    pub name: String,
    pub status: String,
    pub state: String,
    pub cwd: String,
}

/// Parse `claude agents --json` into a PID-keyed map.
pub fn parse_claude_agents(text: &str) -> HashMap<i32, ClaudeAgent> {
    let mut result = HashMap::new();
    let Some(parsed) = parse_json_bounded(text, 5000, 8) else {
        return result;
    };
    let items: &[serde_json::Value] = if let Some(arr) = parsed.as_array() {
        arr
    } else if let Some(arr) = parsed.get("agents").and_then(|v| v.as_array()) {
        arr
    } else if let Some(arr) = parsed.get("sessions").and_then(|v| v.as_array()) {
        arr
    } else {
        return result;
    };

    for item in items.iter().take(128) {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(pid_i64) = obj.get("pid").and_then(|v| v.as_i64()) else {
            continue;
        };
        if pid_i64 <= 1 || pid_i64 > i64::from(i32::MAX) {
            continue;
        }
        let pid = pid_i64 as i32;
        let session_id = {
            let v = obj
                .get("sessionId")
                .or_else(|| obj.get("session_id"))
                .or_else(|| obj.get("id"));
            json_clean_session_id(v)
        };
        let job_id = {
            let primary = json_clean_session_id(obj.get("id"));
            if !primary.is_empty() {
                primary
            } else {
                json_clean_session_id(obj.get("sessionId").or_else(|| obj.get("session_id")))
            }
        };
        result.insert(
            pid,
            ClaudeAgent {
                pid,
                session_id,
                job_id,
                kind: json_ui_str(obj.get("kind"), 24).to_lowercase(),
                name: json_ui_str(obj.get("name"), 80),
                status: json_ui_str(obj.get("status"), 24).to_lowercase(),
                state: json_ui_str(obj.get("state"), 24).to_lowercase(),
                cwd: json_ui_str(obj.get("cwd"), 512),
            },
        );
    }
    result
}

/// Query `claude agents --json` (only when `claude` is on PATH; 2 s deadline).
pub async fn claude_agents() -> HashMap<i32, ClaudeAgent> {
    if which("claude").is_none() {
        return HashMap::new();
    }
    match util::run_cmd(&["claude", "agents", "--json"], Duration::from_millis(2000)).await {
        Ok(out) => parse_claude_agents(&out),
        Err(_) => HashMap::new(),
    }
}

/// Parse `~/.hermes/runtime/active_sessions.json` `{ entries: [{ pid, session_id }] }`.
pub fn hermes_session_by_pid(raw: &serde_json::Value) -> HashMap<i32, String> {
    let mut by_pid = HashMap::new();
    let Some(entries) = raw.get("entries").and_then(|v| v.as_array()) else {
        return by_pid;
    };
    for entry in entries.iter().take(MAX_COLLECTION_ITEMS) {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let id = json_clean_session_id(obj.get("session_id"));
        let Some(pid_i64) = obj.get("pid").and_then(|v| v.as_i64()) else {
            continue;
        };
        if !id.is_empty() && pid_i64 > 0 && pid_i64 <= i64::from(i32::MAX) {
            by_pid.insert(pid_i64 as i32, id);
        }
    }
    by_pid
}

/// Load Hermes active session lease map from `$HERMES_HOME` or `<home>/.hermes`.
pub fn load_hermes_sessions(home: &Path) -> HashMap<i32, String> {
    let base = std::env::var_os("HERMES_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".hermes"));
    let path = base.join("runtime/active_sessions.json");
    let Some(text) = read_regular_file_limited(&path, 1024 * 1024) else {
        return HashMap::new();
    };
    let Some(parsed) = parse_json_bounded(&text, 50_000, 24) else {
        return HashMap::new();
    };
    hermes_session_by_pid(&parsed)
}

/// Sanitize a Hyprland client reference and argv[1..4] into redacted presentation fields.
pub fn session_presentation(window: Option<&HyprClient>, cmd: &[String]) -> (Option<WindowRef>, String) {
    let argv = if cmd.len() > 1 {
        &cmd[1..cmd.len().min(4)]
    } else {
        &[]
    };
    let mut sanitized_args = Vec::with_capacity(argv.len());
    let mut idx = 0;
    while idx < argv.len() {
        let arg = argv[idx].as_str();
        if let Some(caps) = ASSIGNED_CRED_RE.captures(arg) {
            sanitized_args.push(format!("{}=[redacted]", &caps[1]));
            idx += 1;
            continue;
        }
        sanitized_args.push(safe_prompt(arg));
        if BARE_CRED_RE.is_match(arg) && idx + 1 < argv.len() {
            sanitized_args.push("[redacted]".to_owned());
            idx += 2;
        } else {
            idx += 1;
        }
    }
    let win_ref = window.map(|w| WindowRef {
        address: ui_string(&w.address, 128),
        title: ui_string(&safe_prompt(&w.title), 140),
        class: ui_string(&w.class, 128),
        workspace: w.workspace,
    });
    let args = ui_string(&sanitized_args.join(" "), 60);
    (win_ref, args)
}

// ------------------------------------------------------------------ Grok Bot

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Decode an RFC 4648 base32 string (case-insensitive, unpadded or `=`-padded).
/// Returns `""` on empty, `>512` chars, or invalid characters.
pub fn decode_base32(value: &str) -> String {
    if value.is_empty() || value.len() > 512 {
        return String::new();
    }
    let mut bits: u32 = 0;
    let mut acc: u32 = 0;
    let mut bytes = Vec::with_capacity(value.len() * 5 / 8);
    for ch in value.bytes() {
        let upper = ch.to_ascii_uppercase();
        if upper == b'=' {
            break;
        }
        let Some(idx) = BASE32_ALPHABET.iter().position(|&b| b == upper) else {
            return String::new();
        };
        acc = (acc << 5) | (idx as u32);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((acc >> bits) & 0xff) as u8);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Flatten a markdown bot reply into one redacted 140-char plain-text line.
pub fn grok_bot_line(value: &str) -> String {
    let step1 = redact_credentials(&ui_string(value, 480));
    let step2 = FENCED_CODE_RE.replace_all(&step1, " ");
    let step3 = MARKDOWN_STRIP_RE.replace_all(&step2, "");
    let step4 = WHITESPACE_RE.replace_all(&step3, " ");
    let flattened = step4.trim();
    truncate_chars(&redact_credentials(flattened), 140)
}

/// JavaScript truthiness for untrusted JSON values (`!!v`).
fn json_truthy(val: Option<&serde_json::Value>) -> bool {
    match val {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_f64().is_some_and(|x| x.is_finite() && x != 0.0),
        Some(serde_json::Value::String(s)) => !s.is_empty(),
        Some(serde_json::Value::Array(_) | serde_json::Value::Object(_)) => true,
    }
}

/// Parse a JS-like numeric timestamp (`Number(v) || 0`), supporting integer, float, and numeric string values.
fn json_timestamp_ms(val: Option<&serde_json::Value>) -> Option<i64> {
    let num = match val? {
        serde_json::Value::Number(n) => n.as_f64()?,
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    if !num.is_finite() || num == 0.0 || num < (i64::MIN as f64) || num > (i64::MAX as f64) {
        return None;
    }
    Some(num.trunc() as i64)
}

/// Parse one Grok Bot roster row into a [`GrokBotEntry`].
pub fn grok_bot_row(row: &serde_json::Value, now: i64) -> Option<GrokBotEntry> {
    let obj = row.as_object()?;
    let name = json_ui_str(obj.get("name"), 64);
    if name.is_empty() {
        return None;
    }
    let last_text = obj
        .get("lastEntry")
        .and_then(|v| v.as_object())
        .and_then(|m| m.get("text"))
        .and_then(|v| v.as_str())
        .map(grok_bot_line)
        .unwrap_or_default();
    let unread_count = obj
        .get("unreadCount")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite() && n.fract() == 0.0 && *n > 0.0 && *n <= (u64::MAX as f64))
        .map(|n| n as u64)
        .unwrap_or(0);
    let has_unread = json_truthy(obj.get("hasUnread"));
    let unread = if unread_count > 0 {
        unread_count
    } else if has_unread {
        1
    } else {
        0
    };
    let awaiting = json_truthy(obj.get("awaitingUserResponse"));
    let activity = json_timestamp_ms(obj.get("lastActivityAt"))
        .or_else(|| json_timestamp_ms(obj.get("updatedAt")))
        .unwrap_or(0);
    let updated_at = if plausible_timestamp(activity, now) {
        activity
    } else {
        0
    };
    let hidden = json_truthy(obj.get("isHiddenFromSidebar"));
    Some(GrokBotEntry {
        id: json_clean_session_id(obj.get("id")),
        name,
        last_text,
        unread,
        awaiting,
        updated_at,
        hidden,
    })
}

/// Read Grok Bot's persistence roster without ever opening transcript blobs.
pub fn read_grok_bot_roster(home: &Path, now: i64) -> GrokBotState {
    let dir = home.join(".config/Grok Bot/sand-client-persistence");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return GrokBotState::default();
    };
    let mut files: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    files.sort();

    let mut raw_rows: Vec<serde_json::Value> = Vec::new();
    let mut selected = String::new();
    for file in files.into_iter().take(MAX_COLLECTION_ITEMS) {
        let Some(stem) = file.strip_suffix(".blob") else {
            continue;
        };
        let key = decode_base32(stem);
        if key.ends_with(".roster.last-roster") {
            if let Some(text) = read_regular_file_limited(&dir.join(&file), 8 * 1024 * 1024)
                && let Some(parsed) = parse_json_bounded(&text, 50_000, 24)
                && let Some(rows) = parsed
                    .get("value")
                    .and_then(|v| v.get("rows"))
                    .and_then(|v| v.as_array())
            {
                raw_rows.extend(rows.iter().take(MAX_COLLECTION_ITEMS).cloned());
            }
        } else if key.ends_with(".selection.last-agent")
            && let Some(text) = read_regular_file_limited(&dir.join(&file), 1024 * 1024)
            && let Some(parsed) = parse_json_bounded(&text, 50_000, 24)
        {
            let id = json_clean_session_id(parsed.get("value").and_then(|v| v.get("agentId")));
            if !id.is_empty() {
                selected = id;
            }
        }
    }

    let mut bots = Vec::new();
    let mut seen = HashSet::new();
    for row in &raw_rows {
        let Some(bot) = grok_bot_row(row, now) else {
            continue;
        };
        let dedup_key = if !bot.id.is_empty() {
            bot.id.clone()
        } else {
            bot.name.clone()
        };
        if seen.insert(dedup_key) {
            bots.push(bot);
        }
    }
    bots.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
    let sessions = bots.len() as u64;
    let unread = bots.iter().map(|b| b.unread).sum();
    let awaiting = bots.iter().filter(|b| b.awaiting).count() as u64;
    bots.truncate(MAX_GROK_BOT_CARDS);

    GrokBotState {
        present: true,
        sessions,
        unread,
        awaiting,
        selected,
        bots,
    }
}

/// Derive Needs-You attention fields for one Grok Bot entry.
/// Keeps unread count out of `reason` so notification keys remain stable.
pub fn grok_bot_attention(bot: &GrokBotEntry) -> (String, String, String, String) {
    let text = if !bot.last_text.is_empty() {
        bot.last_text.as_str()
    } else {
        bot.name.as_str()
    };
    if bot.awaiting {
        return (
            "waiting".to_owned(),
            format!("{} is waiting for your answer", bot.name),
            "answer".to_owned(),
            text.to_owned(),
        );
    }
    if bot.unread > 0 {
        return (
            "done".to_owned(),
            "has replies you have not read".to_owned(),
            "review".to_owned(),
            format!("{} unread · {}", bot.unread, text),
        );
    }
    (String::new(), String::new(), String::new(), String::new())
}

/// Expand any live `grok-bot` app session into one card per visible roster bot,
/// hiding sidebar-hidden bots and attributing process resources once to the active bot.
pub fn attach_grok_bot_roster(sessions: &mut Vec<AiSession>, grok_bot: &GrokBotState) {
    let visible_bots: Vec<&GrokBotEntry> = grok_bot
        .bots
        .iter()
        .filter(|b| !b.hidden)
        .take(MAX_GROK_BOT_CARDS)
        .collect();
    let selected = clean_session_id(&grok_bot.selected);

    for idx in (0..sessions.len()).rev() {
        if sessions[idx].provider != "grok-bot" {
            continue;
        }
        // Idempotent guard if already expanded into per-bot cards.
        if sessions[idx].name == "Grok Bot" && sessions[idx].cwd.is_empty() {
            continue;
        }
        sessions[idx].project = "Grok Bot".to_owned();
        if visible_bots.is_empty() {
            continue;
        }
        let owner_idx = visible_bots
            .iter()
            .position(|b| !b.id.is_empty() && b.id == selected)
            .unwrap_or(0);
        let base = sessions[idx].clone();
        let expanded: Vec<AiSession> = visible_bots
            .iter()
            .enumerate()
            .map(|(bot_idx, bot)| {
                let (attention, attention_reason, attention_action, attention_detail) =
                    grok_bot_attention(bot);
                let mut card = base.clone();
                card.project = bot.name.clone();
                card.name = "Grok Bot".to_owned();
                card.cwd.clear();
                card.repo_root.clear();
                card.git = None;
                card.changes = None;
                card.ci = None;
                card.session = bot.id.clone();
                card.session_ids = if bot.id.is_empty() {
                    Vec::new()
                } else {
                    vec![bot.id.clone()]
                };
                card.topic = if !bot.last_text.is_empty() {
                    bot.last_text.clone()
                } else {
                    bot.name.clone()
                };
                card.topic_at = bot.updated_at;
                card.resources = if bot_idx == owner_idx {
                    base.resources.clone()
                } else {
                    None
                };
                card.attention = attention;
                card.attention_reason = attention_reason;
                card.attention_action = attention_action;
                card.attention_detail = attention_detail;
                card
            })
            .collect();
        sessions.splice(idx..=idx, expanded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::procfs::parse_whitelisted_environ;
    use infomarchy_core::session::SessionResources;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    fn encode_base32(value: &str) -> String {
        let mut bits = 0u32;
        let mut acc = 0u32;
        let mut out = String::new();
        for &byte in value.as_bytes() {
            acc = (acc << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(BASE32_ALPHABET[((acc >> bits) & 31) as usize] as char);
            }
        }
        if bits > 0 {
            out.push(BASE32_ALPHABET[((acc << (5 - bits)) & 31) as usize] as char);
        }
        out.to_ascii_lowercase()
    }

    // Group A tests (A1–A17)
    #[test]
    fn provider_detection_codex_and_daemons() {
        assert_eq!(provider_of(&v(&["/usr/bin/codex", "--yolo"])), Some("codex"));
        assert_eq!(
            provider_of(&v(&[
                "/usr/lib/chatgpt/resources/codex",
                "-c",
                "features.code_mode_host=true",
                "app-server"
            ])),
            None
        );
        assert_eq!(provider_of(&v(&["codex", "mcp-server"])), None);
    }

    #[test]
    fn provider_detection_grok_bot_and_grok() {
        assert_eq!(
            provider_of(&v(&["/opt/Grok Bot/grok-bot --ozone-platform=wayland --enable-wayland-ime"])),
            Some("grok-bot")
        );
        assert_eq!(
            provider_of(&v(&["/opt/Grok Bot/grok-bot --type=renderer --no-sandbox"])),
            None
        );
        assert_eq!(
            provider_of(&v(&["/opt/Grok Bot/grok-bot --type=zygote --no-zygote-sandbox"])),
            None
        );
        assert_eq!(
            provider_of(&v(&[
                "/opt/Grok Bot/grok-bot",
                "/opt/Grok Bot/resources/app.asar/dist/local-exec-daemon/main.cjs"
            ])),
            None
        );
        assert_eq!(
            provider_of(&v(&[
                "/opt/Grok Bot/chrome_crashpad_handler",
                "--monitor-self-annotation=ptype=crashpad-handler"
            ])),
            None
        );
        assert_eq!(
            provider_of(&v(&[
                "node",
                "/home/u/.local/share/mise/installs/npm-xai-official-grok/latest/bin/grok"
            ])),
            Some("grok")
        );
        assert_eq!(provider_of(&v(&["cat", "/opt/Grok Bot/grok-bot"])), None);
    }

    #[test]
    fn provider_detection_ollama_opencode_hermes_muse_agy_pi() {
        assert_eq!(provider_of(&v(&["ollama", "serve"])), None);
        assert_eq!(provider_of(&v(&["/usr/bin/ollama", "run", "llama3"])), Some("ollama"));
        assert_eq!(provider_of(&v(&["/usr/bin/ollama", "runner", "--model", "qwen"])), Some("ollama"));

        assert_eq!(provider_of(&v(&["opencode", "serve"])), None);
        for sub in ["serve", "web", "acp", "mcp", "github"] {
            assert_eq!(provider_of(&v(&["opencode", sub])), None);
        }
        assert_eq!(provider_of(&v(&["/usr/bin/opencode"])), Some("opencode"));
        assert_eq!(provider_of(&v(&["opencode", "run", "inspect this"])), Some("opencode"));

        assert_eq!(provider_of(&v(&["/home/user/.hermes/bin/hermes"])), Some("hermes"));
        assert_eq!(
            provider_of(&v(&["/home/u/.hermes/venv/bin/python", "-m", "hermes_cli.main", "--yolo"])),
            Some("hermes")
        );
        assert_eq!(
            provider_of(&v(&["/home/u/.hermes/venv/bin/python", "-m", "hermes_cli.main", "chat"])),
            Some("hermes")
        );
        assert_eq!(
            provider_of(&v(&["/home/u/.hermes/venv/bin/python", "-m", "hermes_cli.main", "gateway", "run"])),
            None
        );
        assert_eq!(
            provider_of(&v(&["/home/u/.hermes/venv/bin/python", "-m", "hermes_cli.main", "proxy", "start"])),
            None
        );
        assert_eq!(
            provider_of(&v(&["python", "-m", "hermes_cli.main", "cron", "list"])),
            None
        );

        assert_eq!(provider_of(&v(&["muse"])), Some("muse"));
        assert_eq!(provider_of(&v(&["/home/user/.local/bin/muse"])), Some("muse"));
        assert_eq!(provider_of(&v(&["/home/u/mise/installs/http-muse/latest/muse"])), Some("muse"));
        assert_eq!(provider_of(&v(&["cat", "/usr/bin/muse"])), None);
        assert_eq!(provider_of(&v(&["vim", "notes/muse"])), None);
        assert_eq!(provider_of(&v(&["amuse"])), None);

        assert_eq!(provider_of(&v(&["/usr/bin/antigravity"])), Some("antigravity"));
        assert_eq!(provider_of(&v(&["agy"])), Some("antigravity"));
        assert_eq!(provider_of(&v(&["agy", "remote-control", "start"])), None);
        assert_eq!(provider_of(&v(&["agy", "mic-serve"])), None);

        assert_eq!(provider_of(&v(&["pi"])), Some("pi"));
        assert_eq!(provider_of(&v(&["/home/u/mise/installs/pi/0.85.1/pi/pi"])), Some("pi"));
        assert_eq!(provider_of(&v(&["cat", "/usr/bin/pi"])), None);
        assert_eq!(provider_of(&v(&["vim", "notes/pi"])), None);
    }

    #[test]
    fn provider_detection_interpreters_claude_and_cursor() {
        // A12
        assert_eq!(provider_of(&v(&["cat", "/tmp/claude"])), None);
        assert_eq!(provider_of(&v(&["vim", "/home/x/notes/codex"])), None);
        assert_eq!(provider_of(&v(&["/usr/bin/claude", "--resume", "x"])), Some("claude"));
        assert_eq!(provider_of(&v(&["node", "/opt/claude.js"])), Some("claude"));
        assert_eq!(provider_of(&v(&["bun", "run", "/x/codex"])), Some("codex"));

        // A13 + DirectSDK exclusion
        assert_eq!(
            provider_of(&v(&["/home/u/mise/installs/claude/2.1.259/claude", "daemon", "run", "--origin", "transient"])),
            None
        );
        assert_eq!(
            provider_of(&v(&["claude", "-p", "hi", "--dir", "/tmp/claude-directsdk-abc123"])),
            None
        );
        assert_eq!(provider_of(&v(&["claude", "--resume", "abc"])), Some("claude"));

        // A14
        assert_eq!(provider_of(&v(&["/home/u/.local/bin/cursor-agent"])), Some("cursor"));
        assert_eq!(provider_of(&v(&["cursor-agent", "fix the flaky test"])), Some("cursor"));
        assert_eq!(provider_of(&v(&["cursor-agent", "-p", "summarise this repo"])), Some("cursor"));
        assert_eq!(provider_of(&v(&["cursor-agent", "agent", "fix the build"])), Some("cursor"));
        assert_eq!(provider_of(&v(&["cursor-agent", "persist"])), Some("cursor"));
        assert_eq!(
            provider_of(&v(&[
                "/home/u/.local/bin/cursor-agent",
                "--use-system-ca",
                "/home/u/index.js",
                "--api-key",
                "crsr_deadbeefdeadbeefdeadbeef",
                "--endpoint",
                "https://api2.cursor.sh",
                "worker",
                "start",
                "--worker-dir",
                "/home/u/repos/app",
                "--verbose"
            ])),
            Some("cursor")
        );
        for sub in CURSOR_SERVICE_COMMANDS {
            assert_eq!(provider_of(&v(&["cursor-agent", sub])), None, "sub={sub}");
        }
        assert_eq!(provider_of(&v(&["vim", "notes/cursor-agent"])), None);
    }

    #[test]
    fn background_daemon() {
        assert_eq!(
            background_daemon_kind(&v(&["claude bg-pty-host", "--bg-pty-host", "/tmp/cc.sock"])),
            "claude"
        );
        assert_eq!(background_daemon_kind(&v(&["/usr/bin/claude", "bg-pty-host"])), "claude");
        assert_eq!(background_daemon_kind(&v(&["/usr/bin/claude", "--resume", "x"])), "");
        assert_eq!(background_daemon_kind(&v(&["kitty"])), "");
    }

    #[test]
    fn cursor_worker_detection() {
        let argv = v(&["cursor-agent", "--api-key", "crsr_x", "worker", "start", "--worker-dir", "/a"]);
        assert!(cursor_is_worker(&argv, &[]));
        let env = parse_whitelisted_environ("CURSOR_AGENT_WORKER_EXTENSION=1\0", false);
        assert!(cursor_is_worker(&v(&["cursor-agent"]), &env));
        assert!(!cursor_is_worker(&v(&["cursor-agent"]), &[]));
        let env2 = parse_whitelisted_environ("CURSOR_INVOKED_AS=cursor-agent\0", false);
        assert!(!cursor_is_worker(&v(&["cursor-agent", "fix the worker pool"]), &env2));
        assert!(!cursor_is_worker(&v(&["cursor-agent", "agent", "go"]), &[]));
    }

    #[test]
    fn command_model_parsing() {
        assert_eq!(
            command_model(&v(&["codex", "exec", "--model", "example-model"])).as_deref(),
            Some("example-model")
        );
        assert_eq!(
            command_model(&v(&["claude", "--model=example-model", "-p", "prompt"])).as_deref(),
            Some("example-model")
        );
        assert_eq!(command_model(&v(&["claude", "-m", "opus"])).as_deref(), Some("opus"));
        assert_eq!(command_model(&v(&["claude"])), None);
    }

    #[test]
    fn session_id_extraction_c1() {
        let env = parse_whitelisted_environ(
            "TOKEN=do-not-read\0CODEX_THREAD_ID=01a04631-65f2-7140-a12c-ff1ecbc5d0a4\0",
            true,
        );
        assert_eq!(
            session_id_from("codex", &v(&["codex"]), &env),
            "01a04631-65f2-7140-a12c-ff1ecbc5d0a4"
        );
        assert_eq!(
            session_id_from("claude", &v(&["claude", "--resume", "e28daec7-27df-4c04-a1a4-9898b1a4d60b"]), &[]),
            "e28daec7-27df-4c04-a1a4-9898b1a4d60b"
        );
        assert_eq!(session_id_from("opencode", &v(&["opencode", "-s", "ses_12345678"]), &[]), "ses_12345678");
        assert_eq!(
            session_id_from("pi", &v(&["pi", "--session", "01a079f4-d5cd-7401-b539-8d9e6d780c9f"]), &[]),
            "01a079f4-d5cd-7401-b539-8d9e6d780c9f"
        );
        let env_secret = parse_whitelisted_environ("TOKEN=secret\0", true);
        assert_eq!(session_id_from("codex", &v(&["codex", "--session-id", "../bad"]), &env_secret), "");
    }

    #[test]
    fn claude_agents_and_hermes_leases_b13_b14() {
        let json = r#"[
            {"pid":2149500,"id":"2f866b35","cwd":"/home/u/p","kind":"background","sessionId":"2f866b35-c6d5-4204-a546-7d13608ae3ce","name":"Mark all read button","status":"idle","state":"blocked"},
            {"pid":305287,"cwd":"/home/u/q","kind":"interactive","sessionId":"0e60976f-fc28-4e82-819a-b61afe11b56d","name":"blip-40","status":"busy"},
            {"pid":"junk"},
            null,
            {"pid":7,"sessionId":{"toString":0}}
        ]"#;
        let map = parse_claude_agents(json);
        assert_eq!(map.len(), 3);
        assert_eq!(map[&2149500].kind, "background");
        assert_eq!(map[&2149500].session_id, "2f866b35-c6d5-4204-a546-7d13608ae3ce");
        assert_eq!(map[&2149500].job_id, "2f866b35");
        assert_eq!(map[&305287].job_id, "0e60976f-fc28-4e82-819a-b61afe11b56d");
        assert_eq!(map[&305287].status, "busy");
        assert_eq!(map[&7].session_id, "");
        assert!(parse_claude_agents("not json").is_empty());
        assert_eq!(
            parse_claude_agents(r#"{"agents":[{"pid":99,"id":"abcd1234","status":"idle"}]}"#).len(),
            1
        );
        assert_eq!(
            parse_claude_agents(r#"{"sessions":[{"pid":100,"sessionId":"efgh5678","status":"busy"}]}"#).len(),
            1
        );

        let hermes_raw = serde_json::json!({
            "entries": [
                { "pid": 1046613, "session_id": "20260908_204340_1c9196", "surface": "desktop" },
                { "pid": 4242, "session_id": "20260908_210000_aaaaaa", "surface": "cli" },
                { "pid": 0, "session_id": "20260908_210000_bbbbbb" },
                { "pid": 99, "session_id": "no" },
                null
            ]
        });
        let by_pid = hermes_session_by_pid(&hermes_raw);
        assert_eq!(by_pid.len(), 2);
        assert_eq!(by_pid[&1046613], "20260908_204340_1c9196");
        assert_eq!(by_pid[&4242], "20260908_210000_aaaaaa");
        assert!(hermes_session_by_pid(&serde_json::Value::Null).is_empty());
        assert!(hermes_session_by_pid(&serde_json::json!({"entries": "nope"})).is_empty());
    }

    #[test]
    fn session_presentation_redacts_f1_f2_f3() {
        let win = HyprClient {
            address: "0xabc".into(),
            pid: 1,
            class: "test".into(),
            title: "Authorization: Bearer title-credential-value".into(),
            workspace: 2,
        };
        let (wref, args) = session_presentation(Some(&win), &v(&["aider", "--password", "session-credential-value"]));
        let wref = wref.unwrap();
        assert!(wref.title.starts_with("Authorization: Bearer "));
        assert!(!wref.title.contains("title-credential-value"));
        assert!(!args.contains("session-credential-value"));

        let (_, sep) = session_presentation(None, &v(&["tool", "--token", "abcdefghijklmnop"]));
        let (_, ass) = session_presentation(None, &v(&["tool", "--api-key=qrstuvwxyzabcdef"]));
        assert_eq!(sep, "--token [redacted]");
        assert_eq!(ass, "--api-key=[redacted]");

        let (_, spaced) = session_presentation(None, &v(&["tool", "--token", "two word secret"]));
        assert_eq!(spaced, "--token [redacted]");
        for flag in ["--token", "--api-key", "--password", "--secret"] {
            let (_, a) = session_presentation(None, &v(&["tool", &format!("{flag}=two word secret")]));
            assert_eq!(a, format!("{flag}=[redacted]"));
        }
    }

    #[test]
    fn grok_bot_base32_line_row_and_fanout_h1_h5_g8() {
        // H1
        let encoded = encode_base32("sand.client.slice.client-meta.account-slot");
        assert_eq!(decode_base32(&encoded), "sand.client.slice.client-meta.account-slot");
        assert_eq!(decode_base32("not base32!"), "");
        assert_eq!(decode_base32(""), "");
        assert_eq!(decode_base32(&"a".repeat(600)), "");

        // H2
        assert_eq!(
            grok_bot_line("## Done\n\n- enabled `docker.service`\n- **verified** it"),
            "Done - enabled docker.service - verified it"
        );
        assert_eq!(grok_bot_line("before ```js\nconst secret = 1\n``` after"), "before after");
        assert_eq!(
            grok_bot_line("I sent eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.abcdefghij upstream"),
            "I sent eyJ[redacted] upstream"
        );
        assert_eq!(grok_bot_line(&"x".repeat(400)).chars().count(), 140);
        let ghp = format!("ghp_{}", "A".repeat(36));
        let ntn = format!("ntn_{}", "B".repeat(36));
        assert!(grok_bot_line(&format!("paste {ghp}")).contains("[redacted]"));
        assert!(!grok_bot_line(&format!("paste {ghp}")).contains(&"A".repeat(12)));
        assert!(grok_bot_line(&format!("**{ntn}**")).contains("[redacted]"));
        assert!(!grok_bot_line(&format!("**{ntn}**")).contains(&"B".repeat(12)));

        // H3
        let now = 1_788_480_000_000i64;
        assert!(grok_bot_row(&serde_json::json!({"id": "a", "name": ""}), now).is_none());
        assert!(grok_bot_row(&serde_json::Value::Null, now).is_none());
        let r1 = grok_bot_row(&serde_json::json!({"id": "x", "name": "Scout", "hasUnread": true}), now).unwrap();
        assert_eq!(r1.unread, 1);
        let r2 = grok_bot_row(&serde_json::json!({"id": "x", "name": "Scout", "lastActivityAt": 12}), now).unwrap();
        assert_eq!(r2.updated_at, 0);
        let r3 = grok_bot_row(&serde_json::json!({"id": "x", "name": "Scout", "isHiddenFromSidebar": true}), now).unwrap();
        assert!(r3.hidden);

        // Audit P2: truthy awaitingUserResponse/hasUnread/isHiddenFromSidebar + fractional float timestamps
        let r_float = grok_bot_row(
            &serde_json::json!({
                "id": "14132727-3b9d-4f83-be58-8094b3f861ff",
                "name": "Float Bot",
                "awaitingUserResponse": 1,
                "hasUnread": "yes",
                "isHiddenFromSidebar": 0,
                "lastActivityAt": 1_788_479_999_123.75
            }),
            now,
        )
        .unwrap();
        assert!(r_float.awaiting);
        assert_eq!(r_float.unread, 1);
        assert!(!r_float.hidden);
        assert_eq!(r_float.updated_at, 1_788_479_999_123);

        let r_fallback = grok_bot_row(
            &serde_json::json!({
                "id": "x",
                "name": "Fallback Bot",
                "awaitingUserResponse": "waiting",
                "lastActivityAt": 0.0,
                "updatedAt": 1_788_479_900_000.5
            }),
            now,
        )
        .unwrap();
        assert!(r_fallback.awaiting);
        assert_eq!(r_fallback.updated_at, 1_788_479_900_000);

        let r_falsy = grok_bot_row(
            &serde_json::json!({
                "id": "x",
                "name": "Quiet Bot",
                "awaitingUserResponse": "",
                "hasUnread": 0,
                "lastActivityAt": "1788479800000.25"
            }),
            now,
        )
        .unwrap();
        assert!(!r_falsy.awaiting);
        assert_eq!(r_falsy.unread, 0);
        assert_eq!(r_falsy.updated_at, 1_788_479_800_000);

        // H4 + G8
        let app_res = SessionResources { cpu_pct: 4.0, rss: 900, processes: 12, gpu_memory: None };
        let mut sessions = vec![
            AiSession {
                provider: "grok-bot".into(),
                pid: 42,
                cwd: "~".into(),
                project: "pi".into(),
                topic: "Improving Pi".into(),
                window: Some(WindowRef { address: "0x1".into(), ..Default::default() }),
                resources: Some(app_res.clone()),
                ..Default::default()
            },
            AiSession {
                provider: "claude".into(),
                project: "atmos".into(),
                topic: "Improving atmos".into(),
                ..Default::default()
            },
        ];
        let roster = GrokBotState {
            present: true,
            selected: "8def009d-7484-4ac4-a961-d49a32305685".into(),
            bots: vec![
                GrokBotEntry {
                    id: "14132727-3b9d-4f83-be58-8094b3f861ff".into(),
                    name: "Chief of Staff".into(),
                    last_text: "Docker enabled and verified".into(),
                    unread: 2,
                    awaiting: false,
                    updated_at: 1_700_000_000_000,
                    hidden: false,
                },
                GrokBotEntry {
                    id: "8def009d-7484-4ac4-a961-d49a32305685".into(),
                    name: "QA Engineer".into(),
                    last_text: "shall I run the suite".into(),
                    unread: 0,
                    awaiting: true,
                    updated_at: 1_699_000_000_000,
                    hidden: false,
                },
                GrokBotEntry {
                    id: "6ebe2665-c360-40f0-9eb0-ef3ca62f7a2f".into(),
                    name: "Hidden Bot".into(),
                    last_text: "not on the sidebar".into(),
                    unread: 9,
                    awaiting: false,
                    updated_at: 1_698_000_000_000,
                    hidden: true,
                },
            ],
            ..Default::default()
        };
        attach_grok_bot_roster(&mut sessions, &roster);
        let projects: Vec<&str> = sessions.iter().map(|s| s.project.as_str()).collect();
        assert_eq!(projects, vec!["Chief of Staff", "QA Engineer", "atmos"]);
        assert_eq!(sessions[0].pid, 42);
        assert_eq!(sessions[0].name, "Grok Bot");
        assert_eq!(sessions[0].session, "14132727-3b9d-4f83-be58-8094b3f861ff");
        assert_eq!(sessions[0].attention, "done");
        assert_eq!(sessions[0].attention_action, "review");
        assert_eq!(sessions[0].attention_reason, "has replies you have not read");
        assert_eq!(sessions[0].attention_detail, "2 unread · Docker enabled and verified");
        assert_eq!(sessions[0].cwd, "");
        assert_eq!(sessions[0].resources, None);

        assert_eq!(sessions[1].attention, "waiting");
        assert_eq!(sessions[1].attention_action, "answer");
        assert_eq!(sessions[1].attention_reason, "QA Engineer is waiting for your answer");
        assert_eq!(sessions[1].resources, Some(app_res));
        assert_eq!(sessions[1].event_id(), "grok-bot:8def009d-7484-4ac4-a961-d49a32305685");

        // Stable reason across unread counts (G8)
        let b1 = grok_bot_attention(&GrokBotEntry { name: "Scout".into(), unread: 3, last_text: "three".into(), ..Default::default() });
        let b2 = grok_bot_attention(&GrokBotEntry { name: "Scout".into(), unread: 4, last_text: "four".into(), ..Default::default() });
        assert_eq!(b1.1, b2.1);

        // H5: no roster
        let mut no_roster = vec![AiSession {
            provider: "grok-bot".into(),
            project: "pi".into(),
            topic: "Improving Pi".into(),
            ..Default::default()
        }];
        attach_grok_bot_roster(&mut no_roster, &GrokBotState::default());
        assert_eq!(no_roster.len(), 1);
        assert_eq!(no_roster[0].project, "Grok Bot");
        assert_eq!(no_roster[0].topic, "Improving Pi");
        assert_eq!(no_roster[0].name, "");

        // D4: persistence reader skips transcript blobs
        let tmp = tempfile::tempdir().unwrap();
        let pers = tmp.path().join(".config/Grok Bot/sand-client-persistence");
        std::fs::create_dir_all(&pers).unwrap();
        let acct = "sand.client.slice.account.oauth%7Cuser_1";
        std::fs::write(
            pers.join(format!("{}.blob", encode_base32(&format!("{acct}.roster.last-roster")))),
            serde_json::json!({
                "schemaVersion": 2,
                "value": { "rows": [
                    { "id": "14132727-3b9d-4f83-be58-8094b3f861ff", "name": "Chief of Staff", "lastEntry": { "kind": "text", "text": "**Docker:** enabled `docker.service`\nand verified it" }, "unreadCount": 2, "hasUnread": true, "lastActivityAt": now - 60_000 },
                    { "id": "8def009d-7484-4ac4-a961-d49a32305685", "name": "QA Engineer", "lastEntry": { "kind": "text", "text": "waiting on you" }, "unreadCount": 0, "awaitingUserResponse": true, "lastActivityAt": now - 61_000 },
                    { "id": "nope", "name": "", "lastEntry": {}, "lastActivityAt": now }
                ]}
            }).to_string(),
        ).unwrap();
        std::fs::write(
            pers.join(format!("{}.blob", encode_base32(&format!("{acct}.selection.last-agent")))),
            r#"{"schemaVersion":1,"value":{"agentId":"8def009d-7484-4ac4-a961-d49a32305685"}}"#,
        ).unwrap();
        std::fs::write(
            pers.join(format!("{}.blob", encode_base32(&format!("{acct}.transcript.replicas.14132727")))),
            r#"{"schemaVersion":1,"value":{"entries":[{"kind":"message","role":"user","content":"my private conversation"}]}}"#,
        ).unwrap();
        let state = read_grok_bot_roster(tmp.path(), now);
        assert!(state.present);
        assert_eq!(state.sessions, 2);
        assert_eq!(state.unread, 2);
        assert_eq!(state.awaiting, 1);
        assert_eq!(state.selected, "8def009d-7484-4ac4-a961-d49a32305685");
        assert_eq!(state.bots[0].last_text, "Docker: enabled docker.service and verified it");
        assert!(!serde_json::to_string(&state).unwrap().contains("my private conversation"));
    }

    #[test]
    fn process_session_ids_never_reads_descendant_environ_and_uses_open_fds() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path();
        // Child 20 has CODEX_THREAD_ID in environ (MUST NOT be read) and an open lock fd (MUST be read)
        std::fs::create_dir_all(proc_root.join("20/fd")).unwrap();
        std::fs::write(
            proc_root.join("20/environ"),
            b"CODEX_THREAD_ID=11111111-1111-1111-1111-111111111111\0",
        )
        .unwrap();
        let fd_target = "/home/u/.codex/thread-writer-locks/22222222-2222-2222-2222-222222222222.lock";
        symlink(fd_target, proc_root.join("20/fd/5")).unwrap();

        let mut table = ProcTable::default();
        table.procs.insert(10, crate::proc_table::Proc { pid: 10, ppid: 1, cmd: v(&["codex"]), ..Default::default() });
        table.procs.insert(20, crate::proc_table::Proc { pid: 20, ppid: 10, cmd: v(&["codex-helper"]), ..Default::default() });
        table.index_children();

        let ids = process_session_ids(10, "codex", &v(&["codex"]), &[], &table, proc_root);
        assert_eq!(ids, vec!["22222222-2222-2222-2222-222222222222"]);
    }

    #[test]
    fn credential_redaction_invariants_f4_f7() {
        // F4
        assert_eq!(safe_prompt("implement password reset flow"), "implement password reset flow");
        let s = safe_prompt(r#"Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.private-signature password: "two word secret""#);
        assert_eq!(s, "Authorization: Bearer [redacted] password: [redacted]");
        // F5
        assert_eq!(
            safe_prompt("AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"),
            "AWS_SECRET_ACCESS_KEY=[redacted]"
        );
        assert_eq!(
            safe_prompt("DATABASE_URL=postgres://admin:hunter2@example/db"),
            "DATABASE_URL=postgres://admin:[redacted]@example/db"
        );
        assert_eq!(
            safe_prompt("-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXk\n-----END OPENSSH PRIVATE KEY-----"),
            "[redacted private key]"
        );
        assert_eq!(
            safe_prompt("header eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"),
            "header eyJ[redacted]"
        );
        assert_eq!(safe_prompt("key AKIAIOSFODNN7EXAMPLE used"), "key AKIA[redacted] used");
        assert_eq!(
            safe_prompt("rotate the api key in the secret manager"),
            "rotate the api key in the secret manager"
        );
        for prefix in ["github_pat_", "xai-", "glpat-", "hf_", "sk_live_", "npm_", "ntn_", "crsr_", "ghp_"] {
            assert_eq!(
                safe_prompt(&format!("{prefix}{}", "A".repeat(20))),
                format!("{prefix}[redacted]")
            );
        }
        // F6
        assert_eq!(safe_prompt("token: example_plain_secret_123"), "token: [redacted]");
        assert_eq!(safe_prompt("password: hunter2"), "password: [redacted]");
        assert_eq!(safe_prompt("the token bucket algorithm"), "the token bucket algorithm");
        // F7
        assert!(safe_prompt("cursor-agent --api-key crsr_23c5c84eabae6848bfff5d17542c9c59 worker").contains("--api-key [redacted]"));
        assert_eq!(
            safe_prompt("rotate crsr_23c5c84eabae6848bfff5d17542c9c59 please"),
            "rotate crsr_[redacted] please"
        );
    }
}
