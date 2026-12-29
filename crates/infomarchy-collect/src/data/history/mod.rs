//! Prompt history readers (`claudeHistory`, `codexHistory`, `grokHistory`,
//! `grokBotHistory`, `opencodeHistory`, `piHistory`, `hermesHistory`,
//! `kimiHistory`, `cursorHistory`). Each produces counts, recent rows,
//! heatmap contributions, and provider summaries.

pub mod agy;
pub mod claude;
pub mod codex;
pub mod grok;
pub mod hermes;
pub mod misc;
pub mod opencode;

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use infomarchy_core::heatmap::ActivityHeatmap;
use infomarchy_core::providers::{CodexThread, GrokBotState, ProviderCount, ProvidersState};
use infomarchy_core::session::{AiSession, WindowRef};
use infomarchy_core::RecentTask;
use nix::fcntl::OFlag;

use crate::context::CollectContext;
use crate::data::heatmap;

pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_COLLECTION_ITEMS: usize = 256;
pub const MAX_JSON_NODES: usize = 50_000;
pub const MAX_JSON_DEPTH: usize = 24;

/// Everything the history pass contributes to the snapshot.
#[derive(Debug, Clone, Default)]
pub struct HistoryOutput {
    pub counts: BTreeMap<String, ProviderCount>,
    pub providers: ProvidersState,
    /// Newest first, redacted (`safe_prompt`), `activity_cell` filled.
    pub recent: Vec<RecentTask>,
    pub heatmap: ActivityHeatmap,
    /// Local `YYYY-MM-DD` keys of the 7 heatmap days.
    pub usage_days: Vec<String>,
    /// Codex rollout metadata collected during `codex::read` (reused by `headless_lanes`).
    pub codex_rollouts: HashMap<String, codex::CodexRollout>,
}

/// File identity `(mtime_sec, mtime_nsec, len, ino)` for zero-parse caching on unchanged ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct FileSig {
    pub mtime_sec: i64,
    pub mtime_nsec: i64,
    pub len: u64,
    pub ino: u64,
}

/// SQLite identity combining the main `.db` file and its `-wal` sidecar (if any),
/// so WAL-mode writes always invalidate the cache even when `.db` mtime is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SqliteSig {
    pub db: FileSig,
    pub wal: Option<FileSig>,
}

/// Cached parsed prompt record (already redacted via `safe_prompt`).
#[derive(Debug, Clone)]
pub(crate) struct CachedPrompt {
    pub ts: i64,
    pub project: String,
    pub text: String,
    pub session: String,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedSqliteHistory {
    pub path: PathBuf,
    pub sig: SqliteSig,
    pub start7: i64,
    pub count_timestamps: Vec<i64>,
    pub recent: Vec<CachedPrompt>,
    pub prompts: u64,
    pub sessions: u64,
}

/// Cached parsed `(ts, session, safe_text)` row (used by codex/grok prompt caches).
#[derive(Debug, Clone)]
pub(crate) struct CachedRawRow {
    pub ts: i64,
    pub session: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedCodexRollout {
    pub sig: FileSig,
    pub rollout: Option<(String, codex::CodexRollout)>,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedCodexHist {
    pub path: PathBuf,
    pub sig: FileSig,
    pub prompts: u64,
    pub rows: Vec<CachedRawRow>,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedCodexIndex {
    pub path: PathBuf,
    pub sig: FileSig,
    pub threads: Vec<CodexThread>,
    pub thread_count: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedGrokFile {
    pub sig: FileSig,
    pub rows: Vec<CachedRawRow>,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedGrokBot {
    pub dir: PathBuf,
    pub sigs: Vec<(String, FileSig)>,
    pub cached_now: i64,
    pub state: GrokBotState,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedPiFile {
    pub sig: FileSig,
    pub cwd: String,
    pub session: String,
    pub rows: Vec<(i64, String)>,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedKimiFile {
    pub sig: FileSig,
    pub rows: Vec<(i64, Option<String>)>,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedCursorFile {
    pub sig: FileSig,
    pub rows: Vec<(i64, String)>,
}

/// Persistent incremental-read state (file offsets, mtimes, sqlite cursors,
/// and per-file `(mtime, len, inode)` caches).
#[derive(Debug, Default)]
pub struct HistoryState {
    pub offsets: HashMap<PathBuf, (u64, u64)>,
    /// Cached OpenCode lifetime totals keyed by `"<size>:<mtimeMs>"`.
    pub opencode_totals: Option<(String, u64, u64)>,
    pub(crate) claude: Option<(PathBuf, PathBuf, FileSig, u64, Vec<CachedPrompt>)>,
    pub(crate) codex_rollouts: HashMap<PathBuf, CachedCodexRollout>,
    pub(crate) codex_hist: Option<CachedCodexHist>,
    pub(crate) codex_index: Option<CachedCodexIndex>,
    pub(crate) grok_prompts: HashMap<PathBuf, CachedGrokFile>,
    pub(crate) grok_bot: Option<CachedGrokBot>,
    pub(crate) hermes: Option<CachedSqliteHistory>,
    pub(crate) opencode: Option<CachedSqliteHistory>,
    pub(crate) pi_files: HashMap<PathBuf, CachedPiFile>,
    pub(crate) kimi_files: HashMap<PathBuf, CachedKimiFile>,
    pub(crate) cursor_files: HashMap<PathBuf, CachedCursorFile>,
}

/// Signature of a real regular file (returns `None` for missing files, symlinks, or dirs).
pub(crate) fn file_sig(path: &Path) -> Option<FileSig> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    Some(FileSig {
        mtime_sec: meta.mtime(),
        mtime_nsec: meta.mtime_nsec(),
        len: meta.len(),
        ino: meta.ino(),
    })
}

/// Signature of a SQLite database file + its `-wal` sidecar (if present).
pub(crate) fn sqlite_sig(db_path: &Path) -> Option<SqliteSig> {
    let db = file_sig(db_path)?;
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal = file_sig(Path::new(&wal_os));
    Some(SqliteSig { db, wal })
}

/// True when process environment overrides (e.g. `CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
/// `GROK_HOME`, `HERMES_HOME`, `CURSOR_HOME`, `XDG_DATA_HOME`) should be consulted.
/// Isolated test contexts created via `CollectContext::for_home` have `instance == "test"`,
/// keeping them insulated from the developer's shell environment.
pub(crate) fn use_process_env(ctx: &CollectContext) -> bool {
    ctx.instance != "test"
}

/// `cleanSessionId`: trim, len 8..=128, starts with ASCII alphanumeric, rest `[A-Za-z0-9_-]`.
pub fn clean_session_id(value: &str) -> String {
    let id = value.trim();
    if id.len() >= 8
        && id.len() <= 128
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        id.to_owned()
    } else {
        String::new()
    }
}

/// `dropPartialFirstLine`: drop everything up to and including the first `\n`.
pub fn drop_partial_first_line(text: &str) -> &str {
    match text.find('\n') {
        Some(idx) => &text[idx + 1..],
        None => "",
    }
}

/// Read a regular file with `O_NOFOLLOW | O_NONBLOCK`, rejecting symlinks,
/// FIFOs, sockets, directories, files exceeding `max_bytes`, or reads taking > `max_ms`.
pub fn read_regular_file_limited(path: &Path, max_bytes: usize, max_ms: u64) -> Option<String> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    let started = Instant::now();
    let deadline = Duration::from_millis(max_ms);
    let mut out = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    let mut chunk = [0u8; 64 * 1024];
    loop {
        if started.elapsed() > deadline {
            return None;
        }
        let room = max_bytes.saturating_sub(out.len());
        let to_read = chunk.len().min(room + 1);
        let n = file.read(&mut chunk[..to_read]).ok()?;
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

/// Read at most the first `max_bytes` of a regular file (`O_NOFOLLOW | O_NONBLOCK`).
pub fn read_regular_file_head(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut buf = vec![0u8; max_bytes];
    let n = file.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    buf.truncate(n);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Read the last `max_bytes` of a regular file (`O_NOFOLLOW | O_NONBLOCK`).
fn read_regular_file_tail(path: &Path, max_bytes: usize, max_ms: u64) -> Option<String> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() <= max_bytes as u64 {
        return None;
    }
    let start = meta.len() - max_bytes as u64;
    file.seek(SeekFrom::Start(start)).ok()?;
    let started = Instant::now();
    let deadline = Duration::from_millis(max_ms);
    let mut out = Vec::with_capacity(max_bytes);
    let mut chunk = [0u8; 64 * 1024];
    while out.len() < max_bytes {
        if started.elapsed() > deadline {
            return None;
        }
        let to_read = chunk.len().min(max_bytes - out.len());
        let n = file.read(&mut chunk[..to_read]).ok()?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// `readHistoryTail(path, maxBytes)`: whole file if `<= max_bytes`, else the
/// last `max_bytes` with any partial leading line dropped.
pub fn read_history_tail(path: &Path, max_bytes: usize) -> Option<String> {
    if let Some(whole) = read_regular_file_limited(path, max_bytes, 75) {
        return Some(whole);
    }
    let tail = read_regular_file_tail(path, max_bytes, 150)?;
    Some(drop_partial_first_line(&tail).to_owned())
}

/// Iterative node/depth/fan-out budget check matching `structureWithinBudget`.
pub fn structure_within_budget(
    value: &serde_json::Value,
    max_nodes: usize,
    max_depth: usize,
) -> bool {
    let mut stack = vec![(value, 0usize)];
    let mut nodes = 0usize;
    while let Some((val, depth)) = stack.pop() {
        nodes += 1;
        if nodes > max_nodes || depth > max_depth {
            return false;
        }
        match val {
            serde_json::Value::Array(arr) => {
                if arr.len() > MAX_COLLECTION_ITEMS * 8 {
                    return false;
                }
                for child in arr {
                    stack.push((child, depth + 1));
                }
            }
            serde_json::Value::Object(map) => {
                if map.len() > MAX_COLLECTION_ITEMS * 8 {
                    return false;
                }
                for child in map.values() {
                    stack.push((child, depth + 1));
                }
            }
            _ => {}
        }
    }
    true
}

/// Parse JSON and validate node count and nesting depth.
pub fn parse_json_bounded_depth(
    text: &str,
    max_nodes: usize,
    max_depth: usize,
) -> Option<serde_json::Value> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    structure_within_budget(&v, max_nodes, max_depth).then_some(v)
}

/// Directory entry names (empty on error).
pub(crate) fn ls_names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// True iff `path` exists as a real directory (not a symlink).
pub(crate) fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_dir())
        .unwrap_or(false)
}

/// True iff `path` exists as a real regular file (not a symlink).
pub(crate) fn is_real_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_file())
        .unwrap_or(false)
}

/// File mtime as epoch milliseconds, or 0 if unreadable / not a regular file.
pub(crate) fn file_mtime_ms(path: &Path) -> i64 {
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| !m.file_type().is_symlink() && m.is_file())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Parse an ISO-8601 / RFC3339 timestamp string into epoch milliseconds.
pub(crate) fn parse_iso_ms(s: &str) -> Option<i64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp_millis());
    }
    // Fallback for ISO timestamps with space or without offset (local).
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(trimmed, fmt) {
            use chrono::{Local, TimeZone};
            if let Some(dt) = Local.from_local_datetime(&ndt).earliest() {
                return Some(dt.timestamp_millis());
            }
        }
    }
    None
}

/// Extract a numeric timestamp (number or numeric string) as f64.
pub(crate) fn json_f64(v: Option<&serde_json::Value>) -> Option<f64> {
    match v? {
        serde_json::Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok().filter(|x| x.is_finite()),
        _ => None,
    }
}

/// Record a prompt timestamp into `out.heatmap` and `out.counts`.
pub(crate) fn bump_and_count(out: &mut HistoryOutput, now: i64, provider: &str, ts: i64) {
    heatmap::bump_activity(&mut out.heatmap, ts, now, provider);
    if !heatmap::plausible_timestamp(ts, now) {
        return;
    }
    let today_start = out.heatmap.days.last().copied().unwrap_or_else(|| heatmap::local_day_start(now));
    let start7 = out.heatmap.start;
    let c = out.counts.entry(provider.to_owned()).or_default();
    c.total += 1;
    if ts >= today_start {
        c.today += 1;
    }
    if ts >= start7 {
        c.week += 1;
    }
}

/// Run all provider readers for this tick.
pub fn collect_history(ctx: &CollectContext, state: &mut HistoryState) -> HistoryOutput {
    let hm = heatmap::empty_heatmap(ctx.now);
    let usage_days = hm.days.iter().map(|&d| heatmap::local_day_key(d)).collect();
    let mut out = HistoryOutput {
        usage_days,
        heatmap: hm,
        ..Default::default()
    };

    claude::read(ctx, state, &mut out);
    codex::read(ctx, state, &mut out);
    grok::read(ctx, state, &mut out);
    hermes::read(ctx, state, &mut out);
    opencode::read(ctx, state, &mut out);
    misc::read(ctx, state, &mut out);
    agy::read(ctx, state, &mut out);

    // Newest first, with activityCell filled and UI string hygiene enforced.
    out.recent.sort_by_key(|e| std::cmp::Reverse(e.ts));
    for entry in &mut out.recent {
        entry.activity_cell = heatmap::activity_cell_index(entry.ts, &out.heatmap.days);
        entry.project = infomarchy_core::redact::ui_string(&entry.project, 512);
        entry.session = infomarchy_core::redact::ui_string(&entry.session, 128);
        entry.text = infomarchy_core::redact::ui_string(&entry.text, 140);
    }

    out
}

/// `linkRecentToLive`: mark recent rows that belong to a live session.
pub fn link_recent_to_live(recent: &mut [RecentTask], sessions: &[AiSession]) {
    let mut live_by_session: HashMap<(&str, String), &AiSession> = HashMap::new();
    for s in sessions {
        if s.session_ids.is_empty() {
            let id = clean_session_id(&s.session);
            if !id.is_empty() {
                live_by_session.insert((s.provider.as_str(), id), s);
            }
        } else {
            for raw in &s.session_ids {
                let id = clean_session_id(raw);
                if !id.is_empty() {
                    live_by_session.insert((s.provider.as_str(), id), s);
                }
            }
        }
    }

    for entry in recent.iter_mut() {
        let id = clean_session_id(&entry.session);
        let live = if id.is_empty() {
            None
        } else {
            live_by_session.get(&(entry.provider.as_str(), id)).copied()
        };
        entry.live = live.is_some();
        entry.window = live.and_then(|s| s.window.as_ref()).map(|w| WindowRef {
            address: w.address.clone(),
            workspace: w.workspace,
            title: String::new(),
            class: String::new(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // D13 & D14
    #[test]
    fn drop_partial_first_line_and_read_history_tail() {
        assert_eq!(drop_partial_first_line("mp\":1}\n{\"ok\":true}\n"), "{\"ok\":true}\n");
        assert_eq!(drop_partial_first_line("no newline at all"), "");

        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("history.jsonl");
        let mut content = String::new();
        let padding = "x".repeat(200);
        for _ in 0..200 {
            content.push_str(&format!("{{\"timestamp\":1,\"display\":\"{padding}\"}}\n"));
        }
        content.push_str("{\"timestamp\":2,\"display\":\"NEWEST\"}\n");
        std::fs::write(&p, &content).unwrap();

        // Whole file when <= cap
        let whole = read_history_tail(&p, content.len() + 100).unwrap();
        assert_eq!(whole.len(), content.len());

        // Tail when > cap: contains newest, every non-empty line parses cleanly
        let tail = read_history_tail(&p, 4096).unwrap();
        assert!(tail.contains("NEWEST"));
        let lines: Vec<&str> = tail.lines().filter(|l| !l.is_empty()).collect();
        assert!(!lines.is_empty());
        for line in lines {
            assert!(serde_json::from_str::<serde_json::Value>(line).is_ok(), "bad line: {line}");
        }
    }

    // F8 & F10
    #[test]
    fn read_regular_file_limited_and_parse_json_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("ok.txt");
        std::fs::write(&f, "hello").unwrap();
        assert_eq!(read_regular_file_limited(&f, 10, 75).as_deref(), Some("hello"));
        assert_eq!(read_regular_file_limited(&f, 4, 75), None);
        assert_eq!(read_regular_file_limited(dir.path(), 100, 75), None);

        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&f, &link).unwrap();
        assert_eq!(read_regular_file_limited(&link, 100, 75), None);

        // Depth 20 with max_depth 8 -> None
        let deep = "[".repeat(20) + &"]".repeat(20);
        assert!(parse_json_bounded_depth(&deep, 1000, 8).is_none());
        // 50-element array with max_nodes 10 -> None
        let wide = format!("[{}]", vec!["1"; 50].join(","));
        assert!(parse_json_bounded_depth(&wide, 10, 8).is_none());
        // Valid small object passes
        assert!(parse_json_bounded_depth("{\"ok\":[1,2,3]}", 100, 8).is_some());
    }

    #[test]
    fn link_recent_to_live_matches_provider_and_session() {
        let mut recent = vec![
            RecentTask {
                provider: "claude".into(),
                session: "aaaaaaaa-1111-2222-3333-444444444444".into(),
                ..Default::default()
            },
            RecentTask {
                provider: "codex".into(),
                session: "aaaaaaaa-1111-2222-3333-444444444444".into(),
                ..Default::default()
            },
        ];
        let sessions = vec![AiSession {
            provider: "claude".into(),
            session: "aaaaaaaa-1111-2222-3333-444444444444".into(),
            session_ids: vec!["aaaaaaaa-1111-2222-3333-444444444444".into()],
            window: Some(WindowRef {
                address: "0xabc".into(),
                workspace: 2,
                title: "t".into(),
                class: "c".into(),
            }),
            ..Default::default()
        }];
        link_recent_to_live(&mut recent, &sessions);
        assert!(recent[0].live);
        assert_eq!(recent[0].window.as_ref().unwrap().address, "0xabc");
        assert_eq!(recent[0].window.as_ref().unwrap().workspace, 2);
        assert!(!recent[1].live);
        assert!(recent[1].window.is_none());
    }
}
