//! `grok` + `grokBot` history readers (`grokHistory()`, `grokBotHistory()`,
//! `decodeProjectDir()`, `decodeBase32()`, `grokBotLine()`, `grokBotRow()` in
//! `collector.ts`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use infomarchy_core::providers::{GrokBotEntry, GrokBotState, ProviderHistory};
use infomarchy_core::redact::{redact_credentials, safe_prompt, truncate_chars, ui_string};
use infomarchy_core::RecentTask;
use regex::Regex;

use crate::context::CollectContext;
use crate::data::heatmap;

use super::{
    bump_and_count, clean_session_id, file_sig, is_real_dir, json_f64, ls_names, parse_iso_ms,
    parse_json_bounded_depth, read_history_tail, read_regular_file_limited, use_process_env,
    CachedGrokBot, CachedGrokFile, CachedRawRow, FileSig, HistoryOutput, HistoryState,
    MAX_COLLECTION_ITEMS, MAX_FILE_BYTES,
};

pub const MAX_GROK_BOT_CARDS: usize = 12;

static FENCED_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```.*?(?:```|$)").expect("static regex"));

static MARKDOWN_STRIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[*_`#>]+").expect("static regex"));

static WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("static regex"));

pub fn grok_base_dir(ctx: &CollectContext) -> PathBuf {
    if use_process_env(ctx)
        && let Ok(dir) = std::env::var("GROK_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    ctx.home.join(".grok")
}

/// Percent-decode a Grok session directory name; fall back to the raw string
/// if any `%` escape is malformed or yields invalid UTF-8 (`decodeProjectDir`).
pub fn decode_project_dir(dir: &str) -> String {
    let bytes = dir.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return dir.to_owned();
            }
            let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) else {
                return dir.to_owned();
            };
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| dir.to_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_grok_prompt_file(path: &Path) -> Option<Vec<CachedRawRow>> {
    let history = read_history_tail(path, MAX_FILE_BYTES)?;
    let mut rows = Vec::new();
    for line in history.split('\n').filter(|l| !l.is_empty()) {
        let Some(e) = parse_json_bounded_depth(line, 2048, 12) else {
            continue;
        };
        let Some(ts) = e.get("timestamp").and_then(|v| v.as_str()).and_then(parse_iso_ms) else {
            continue;
        };
        let session = e.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
        let prompt = e.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
        rows.push(CachedRawRow { ts, session: session.to_owned(), text: safe_prompt(prompt) });
    }
    Some(rows)
}

/// Read Grok CLI prompt history and session dirs from `base` (uncached).
pub fn read_grok_from(base: &Path, ctx: &CollectContext, out: &mut HistoryOutput) {
    let mut temp_state = HistoryState::default();
    read_grok_cached(base, ctx, &mut temp_state, out);
}

fn read_grok_cached(
    base: &Path,
    ctx: &CollectContext,
    state: &mut HistoryState,
    out: &mut HistoryOutput,
) {
    if !base.exists() {
        out.providers.grok = ProviderHistory { present: false, ..Default::default() };
        return;
    }

    let mut session_ids = HashSet::new();
    let mut seen_prompt_files = HashSet::new();
    let sessions_root = base.join("sessions");
    for dir in ls_names(&sessions_root) {
        let full = sessions_root.join(&dir);
        if !is_real_dir(&full) {
            continue;
        }
        let cwd_file = read_regular_file_limited(&full.join(".cwd"), 4096, 75)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let project_abs = cwd_file.unwrap_or_else(|| decode_project_dir(&dir));
        let project = ctx.tilde(&project_abs);

        let prompt_path = full.join("prompt_history.jsonl");
        if let Some(sig) = file_sig(&prompt_path) {
            seen_prompt_files.insert(prompt_path.clone());
            let rows = if let Some(hit) = state.grok_prompts.get(&prompt_path)
                && hit.sig == sig
            {
                hit.rows.clone()
            } else if let Some(parsed) = parse_grok_prompt_file(&prompt_path) {
                state
                    .grok_prompts
                    .insert(prompt_path, CachedGrokFile { sig, rows: parsed.clone() });
                parsed
            } else if let Some(prev) = state.grok_prompts.get(&prompt_path) {
                prev.rows.clone()
            } else {
                Vec::new()
            };
            for row in rows {
                if !row.session.is_empty() {
                    session_ids.insert(row.session.clone());
                }
                bump_and_count(out, ctx.now, "grok", row.ts);
                if heatmap::plausible_timestamp(row.ts, ctx.now) {
                    out.recent.push(RecentTask {
                        provider: "grok".into(),
                        ts: row.ts,
                        project: project.clone(),
                        text: row.text,
                        session: row.session,
                        activity_cell: -1,
                        live: false,
                        window: None,
                        pid: None,
                    });
                }
            }
        }

        // Count session subdirectories that have not been prompted yet (Grok >= 1.0).
        for entry in ls_names(&full).into_iter().take(MAX_COLLECTION_ITEMS) {
            if clean_session_id(&entry).is_empty() || session_ids.contains(&entry) {
                continue;
            }
            if is_real_dir(&full.join(&entry)) {
                session_ids.insert(entry);
            }
        }
    }
    state.grok_prompts.retain(|k, _| seen_prompt_files.contains(k));

    // Active sessions (optional). Note `ProviderHistory.active` is `Option<Vec<String>>` in core.
    let active_ids = read_regular_file_limited(&base.join("active_sessions.json"), MAX_FILE_BYTES, 75)
        .and_then(|t| parse_json_bounded_depth(&t, super::MAX_JSON_NODES, super::MAX_JSON_DEPTH))
        .and_then(|v| v.as_array().cloned())
        .map(|arr| {
            arr.into_iter()
                .take(MAX_COLLECTION_ITEMS)
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    if let Some(sid) = obj.get("session_id").and_then(|s| s.as_str()) {
                        let clean = clean_session_id(sid);
                        if !clean.is_empty() {
                            return Some(clean);
                        }
                    }
                    let pid = obj.get("pid").and_then(|p| p.as_i64()).filter(|&p| p > 0)?;
                    Some(pid.to_string())
                })
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());

    out.providers.grok = ProviderHistory {
        present: true,
        sessions: Some(session_ids.len() as u64),
        active: active_ids,
        ..Default::default()
    };
}

/// RFC 4648 base32 decoder (case-insensitive, stops at `=`, rejects empty / >512 / invalid).
pub fn decode_base32(value: &str) -> String {
    if value.is_empty() || value.len() > 512 {
        return String::new();
    }
    let mut bits: u32 = 0;
    let mut acc: u32 = 0;
    let mut bytes = Vec::with_capacity(value.len() * 5 / 8);
    for ch in value.bytes() {
        if ch == b'=' {
            break;
        }
        let idx = match ch.to_ascii_uppercase() {
            b'A'..=b'Z' => (ch.to_ascii_uppercase() - b'A') as u32,
            b'2'..=b'7' => (ch - b'2' + 26) as u32,
            _ => return String::new(),
        };
        acc = (acc << 5) | idx;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((acc >> bits) & 0xff) as u8);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Flatten a Grok Bot markdown reply into a redacted one-line summary (≤140 chars).
/// Redacts BOTH before and after stripping markdown so tokens like `ghp_...`
/// or `**ntn_...**` do not lose their prefix before redaction.
pub fn grok_bot_line(value: &str) -> String {
    let pre = redact_credentials(&ui_string(value, 480));
    let no_code = FENCED_CODE_RE.replace_all(&pre, " ");
    let no_md = MARKDOWN_STRIP_RE.replace_all(&no_code, "");
    let collapsed = WS_RE.replace_all(&no_md, " ");
    let trimmed = collapsed.trim();
    truncate_chars(&redact_credentials(trimmed), 140)
}

/// Parse one row from a Grok Bot roster slice into a [`GrokBotEntry`].
pub fn grok_bot_row(row: &serde_json::Value, now: i64) -> Option<GrokBotEntry> {
    let obj = row.as_object()?;
    let name = ui_string(obj.get("name").and_then(|v| v.as_str())?, 64);
    if name.is_empty() {
        return None;
    }
    let last_text = obj
        .get("lastEntry")
        .and_then(|v| v.as_object())
        .and_then(|l| l.get("text"))
        .and_then(|v| v.as_str())
        .map(grok_bot_line)
        .unwrap_or_default();

    let unread_count = obj.get("unreadCount").and_then(|v| v.as_i64()).unwrap_or(0);
    let has_unread = obj.get("hasUnread").and_then(|v| v.as_bool()).unwrap_or(false);
    let unread = if unread_count > 0 {
        unread_count as u64
    } else if has_unread {
        1
    } else {
        0
    };

    let awaiting = obj
        .get("awaitingUserResponse")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let activity = json_f64(obj.get("lastActivityAt"))
        .filter(|&n| n > 0.0)
        .or_else(|| json_f64(obj.get("updatedAt")).filter(|&n| n > 0.0))
        .map(|n| n as i64)
        .unwrap_or(0);
    let updated_at = if heatmap::plausible_timestamp(activity, now) {
        activity
    } else {
        0
    };

    let hidden = obj
        .get("isHiddenFromSidebar")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let id = clean_session_id(obj.get("id").and_then(|v| v.as_str()).unwrap_or(""));

    Some(GrokBotEntry { id, name, last_text, unread, awaiting, updated_at, hidden })
}

/// Read Grok Bot roster & selection persistence slices (never opens transcript blobs).
pub fn read_grok_bot_from(dir: &Path, now: i64) -> GrokBotState {
    read_grok_bot_from_checked(dir, now).0
}

fn read_grok_bot_from_checked(dir: &Path, now: i64) -> (GrokBotState, bool) {
    if !dir.exists() {
        return (GrokBotState { present: false, ..Default::default() }, true);
    }

    let mut rows = Vec::new();
    let mut selected = String::new();
    let mut complete = true;
    for file in ls_names(dir).into_iter().take(MAX_COLLECTION_ITEMS) {
        let Some(stem) = file.strip_suffix(".blob") else {
            continue;
        };
        let key = decode_base32(stem);
        if key.ends_with(".roster.last-roster") {
            let Some(text) = read_regular_file_limited(&dir.join(&file), MAX_FILE_BYTES, 75) else {
                complete = false;
                continue;
            };
            let Some(v) =
                parse_json_bounded_depth(&text, super::MAX_JSON_NODES, super::MAX_JSON_DEPTH)
            else {
                complete = false;
                continue;
            };
            if let Some(arr) = v
                .get("value")
                .and_then(|x| x.get("rows"))
                .and_then(|x| x.as_array())
            {
                rows.extend(arr.iter().take(MAX_COLLECTION_ITEMS).cloned());
            }
        } else if key.ends_with(".selection.last-agent") {
            let Some(text) = read_regular_file_limited(&dir.join(&file), MAX_FILE_BYTES, 75) else {
                complete = false;
                continue;
            };
            let Some(v) =
                parse_json_bounded_depth(&text, super::MAX_JSON_NODES, super::MAX_JSON_DEPTH)
            else {
                complete = false;
                continue;
            };
            if let Some(agent_id) = v
                .get("value")
                .and_then(|x| x.get("agentId"))
                .and_then(|x| x.as_str())
            {
                let clean = clean_session_id(agent_id);
                if !clean.is_empty() {
                    selected = clean;
                }
            }
        }
    }

    let mut bots = Vec::new();
    let mut seen = HashSet::new();
    for row in &rows {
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
    bots.sort_by_key(|b| std::cmp::Reverse(b.updated_at));

    let sessions = bots.len() as u64;
    let unread = bots.iter().map(|b| b.unread).sum();
    let awaiting = bots.iter().filter(|b| b.awaiting).count() as u64;
    bots.truncate(MAX_GROK_BOT_CARDS);

    (GrokBotState { present: true, sessions, unread, awaiting, selected, bots }, complete)
}

/// Read Grok + Grok Bot history for this tick (cached by `(mtime, len, ino)` in `state`).
pub fn read(ctx: &CollectContext, state: &mut HistoryState, out: &mut HistoryOutput) {
    read_grok_cached(&grok_base_dir(ctx), ctx, state, out);
    let bot_dir = ctx.home.join(".config/Grok Bot/sand-client-persistence");
    if !bot_dir.exists() {
        state.grok_bot = None;
        out.providers.grok_bot = GrokBotState { present: false, ..Default::default() };
        return;
    }
    let mut sigs: Vec<(String, FileSig)> = ls_names(&bot_dir)
        .into_iter()
        .take(MAX_COLLECTION_ITEMS)
        .filter(|f| f.ends_with(".blob"))
        .filter_map(|f| file_sig(&bot_dir.join(&f)).map(|s| (f, s)))
        .collect();
    sigs.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(ref c) = state.grok_bot
        && c.dir == bot_dir
        && c.sigs == sigs
        && ctx.now >= c.cached_now
    {
        out.providers.grok_bot = c.state.clone();
        return;
    }
    let (parsed, complete) = read_grok_bot_from_checked(&bot_dir, ctx.now);
    if complete {
        state.grok_bot = Some(CachedGrokBot {
            dir: bot_dir,
            sigs,
            cached_now: ctx.now,
            state: parsed.clone(),
        });
        out.providers.grok_bot = parsed;
    } else if let Some(ref prev) = state.grok_bot
        && prev.dir == bot_dir
    {
        // Preserve prior good state (with old sigs) so next tick retries.
        out.providers.grok_bot = prev.state.clone();
    } else {
        out.providers.grok_bot = parsed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_base32_lower(input: &str) -> String {
        const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
        let mut out = String::new();
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        for &b in input.as_bytes() {
            acc = (acc << 8) | b as u32;
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(ALPHA[((acc >> bits) & 31) as usize] as char);
            }
        }
        if bits > 0 {
            out.push(ALPHA[((acc << (5 - bits)) & 31) as usize] as char);
        }
        out
    }

    // D12
    #[test]
    fn decode_project_dir_handles_literal_percent() {
        assert_eq!(decode_project_dir("100%home%2Fpi"), "100%home%2Fpi");
        assert_eq!(decode_project_dir("%2Fhome%2Fdev"), "/home/dev");
    }

    // H1
    #[test]
    fn decode_base32_roundtrips_and_rejects_invalid() {
        let key = "sand.client.slice.client-meta.account-slot";
        assert_eq!(decode_base32(&encode_base32_lower(key)), key);
        assert_eq!(decode_base32("not base32!"), "");
        assert_eq!(decode_base32(""), "");
        assert_eq!(decode_base32(&"a".repeat(600)), "");
    }

    // H2
    #[test]
    fn grok_bot_line_flattens_and_redacts() {
        assert_eq!(
            grok_bot_line("## Done\n\n- enabled `docker.service`\n- **verified** it"),
            "Done - enabled docker.service - verified it"
        );
        assert_eq!(grok_bot_line("before ```\ncode\n``` after"), "before after");
        assert_eq!(
            grok_bot_line("jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3OCJ9.abcdefghijkl"),
            "jwt eyJ[redacted]"
        );
        assert!(grok_bot_line(&"x".repeat(300)).chars().count() <= 140);
        let ghp_out = grok_bot_line("use **ghp_ABCDEFGHIJKLMNOP12345** and **ntn_1234567890abcdef**");
        assert_eq!(ghp_out, "use ghp[redacted] and ntn[redacted]");
        assert!(!ghp_out.contains("ABCDEFGHIJKL"));
        assert!(!ghp_out.contains("1234567890ab"));
    }

    // H3
    #[test]
    fn grok_bot_row_validation_and_defaults() {
        let now = 1_788_500_000_000_i64;
        assert!(grok_bot_row(&serde_json::Value::Null, now).is_none());
        assert!(grok_bot_row(&serde_json::json!({"id":"12345678"}), now).is_none());

        let r = grok_bot_row(
            &serde_json::json!({
                "id": "14132727-3b9d-4f83-be58-8094b3f861ff",
                "name": "Scout",
                "hasUnread": true,
                "lastActivityAt": 12,
                "isHiddenFromSidebar": true
            }),
            now,
        )
        .unwrap();
        assert_eq!(r.unread, 1);
        assert_eq!(r.updated_at, 0);
        assert!(r.hidden);
    }

    // D1, D2
    #[test]
    fn grok_history_reads_prompts_and_session_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let iso = chrono::DateTime::from_timestamp_millis(now - 60_000)
            .unwrap()
            .to_rfc3339();
        let group = dir.path().join(".grok/sessions/long-hash-dir");
        std::fs::create_dir_all(group.join("11111111-2222-3333-4444-555555555555")).unwrap();
        std::fs::create_dir_all(group.join("22222222-2222-3333-4444-555555555555")).unwrap();
        std::fs::write(group.join(".cwd"), "/srv/very/long/workspace\n").unwrap();
        std::fs::write(
            group.join("prompt_history.jsonl"),
            [
                serde_json::json!({
                    "timestamp": iso,
                    "session_id": "11111111-2222-3333-4444-555555555555",
                    "prompt": "deploy with api key: supersecret123"
                })
                .to_string(),
                serde_json::json!({
                    "timestamp": iso,
                    "session_id": "11111111-2222-3333-4444-555555555555",
                    "prompt": "use ntn_1234567890abcdefghij"
                })
                .to_string(),
            ]
            .join("\n")
                + "\n",
        )
        .unwrap();

        let mut state = HistoryState::default();
        let out = super::super::collect_history(&ctx, &mut state);
        assert!(out.providers.grok.present);
        assert_eq!(out.providers.grok.sessions, Some(2));
        assert_eq!(out.counts["grok"].today, 2);
        assert_eq!(out.recent[0].project, "/srv/very/long/workspace");
        let texts: Vec<&str> = out.recent.iter().map(|r| r.text.as_str()).collect();
        assert!(texts.contains(&"deploy with api key: [redacted]"));
        assert!(texts.contains(&"use ntn_[redacted]"));
    }

    // D4
    #[test]
    fn grok_bot_reads_roster_and_ignores_transcript_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let pdir = dir.path().join("sand-client-persistence");
        std::fs::create_dir_all(&pdir).unwrap();
        let agent_id = "14132727-3b9d-4f83-be58-8094b3f861ff";
        let roster_key = "sand.client.slice.account.oauth%7Cuser_1.roster.last-roster";
        let sel_key = "sand.client.slice.account.oauth%7Cuser_1.selection.last-agent";
        let tr_key = format!("sand.client.slice.account.oauth%7Cuser_1.transcript.replicas.{agent_id}");

        std::fs::write(
            pdir.join(format!("{}.blob", encode_base32_lower(roster_key))),
            serde_json::json!({
                "schemaVersion": 2,
                "value": {
                    "rows": [
                        {
                            "id": agent_id,
                            "name": "Chief of Staff",
                            "lastEntry": {"kind": "text", "text": "**Docker**: enabled `docker.service` and verified it"},
                            "unreadCount": 2,
                            "awaitingUserResponse": false,
                            "lastActivityAt": now - 5_000
                        },
                        {
                            "id": "8def009d-7484-4ac4-a961-d49a32305685",
                            "name": "QA Engineer",
                            "lastEntry": {"kind": "text", "text": "shall I run the suite"},
                            "unreadCount": 0,
                            "awaitingUserResponse": true,
                            "lastActivityAt": now - 10_000
                        },
                        {"id": "nameless-1234", "name": ""}
                    ]
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            pdir.join(format!("{}.blob", encode_base32_lower(sel_key))),
            serde_json::json!({"schemaVersion": 1, "value": {"agentId": agent_id}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            pdir.join(format!("{}.blob", encode_base32_lower(&tr_key))),
            "SECRET_TRANSCRIPT_DO_NOT_READ",
        )
        .unwrap();

        let state = read_grok_bot_from(&pdir, now);
        assert!(state.present);
        assert_eq!(state.sessions, 2);
        assert_eq!(state.unread, 2);
        assert_eq!(state.awaiting, 1);
        assert_eq!(state.selected, agent_id);
        let names: Vec<&str> = state.bots.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, vec!["Chief of Staff", "QA Engineer"]);
        assert_eq!(state.bots[0].last_text, "Docker: enabled docker.service and verified it");
        let serialized = serde_json::to_string(&state).unwrap();
        assert!(!serialized.contains("SECRET_TRANSCRIPT_DO_NOT_READ"));
    }

    // Round 2 P1: unreadable prompt_history.jsonl / Grok Bot blob must not cache empty.
    #[test]
    fn grok_unreadable_files_do_not_cache_empty_and_recover() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let iso = chrono::DateTime::from_timestamp_millis(now - 60_000)
            .unwrap()
            .to_rfc3339();

        let group = dir.path().join(".grok/sessions/proj");
        std::fs::create_dir_all(&group).unwrap();
        let prompt_path = group.join("prompt_history.jsonl");
        std::fs::write(
            &prompt_path,
            serde_json::json!({
                "timestamp": iso,
                "session_id": "11111111-2222-3333-4444-555555555555",
                "prompt": "grok recovery prompt"
            })
            .to_string()
                + "\n",
        )
        .unwrap();

        let pdir = dir.path().join(".config/Grok Bot/sand-client-persistence");
        std::fs::create_dir_all(&pdir).unwrap();
        let roster_key = "sand.client.slice.account.oauth%7Cuser_1.roster.last-roster";
        let roster_blob = pdir.join(format!("{}.blob", encode_base32_lower(roster_key)));
        std::fs::write(
            &roster_blob,
            serde_json::json!({
                "schemaVersion": 2,
                "value": {
                    "rows": [{
                        "id": "14132727-3b9d-4f83-be58-8094b3f861ff",
                        "name": "Scout",
                        "lastActivityAt": now - 5_000
                    }]
                }
            })
            .to_string(),
        )
        .unwrap();

        for p in [&prompt_path, &roster_blob] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o000)).unwrap();
        }

        let mut state = HistoryState::default();
        let blocked = super::super::collect_history(&ctx, &mut state);
        assert_eq!(blocked.recent.len(), 0);
        assert_eq!(blocked.providers.grok_bot.sessions, 0);
        assert!(state.grok_prompts.is_empty());
        assert!(state.grok_bot.is_none());

        for p in [&prompt_path, &roster_blob] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let recovered = super::super::collect_history(&ctx, &mut state);
        assert_eq!(recovered.recent.len(), 1);
        assert_eq!(recovered.recent[0].text, "grok recovery prompt");
        assert_eq!(recovered.providers.grok_bot.sessions, 1);
        assert_eq!(recovered.providers.grok_bot.bots[0].name, "Scout");
        assert!(state.grok_bot.is_some());
    }
}
