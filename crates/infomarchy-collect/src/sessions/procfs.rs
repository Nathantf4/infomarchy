//! /proc scanning (`scanProcs`) and per-process readers. Implements
//! `ProcTable::scan` (call `crate::proc_table::ProcTable::index_children`
//! after filling). Only documented multiplexer env vars may be read from
//! `/proc/<pid>/environ` (`HERDR_*`, `BOOMUX_*`, `TMUX`, `TMUX_PANE`,
//! `CURSOR_AGENT_WORKER_EXTENSION`) and never for headless agents.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Instant;

use nix::fcntl::OFlag;
use nix::unistd::{SysconfVar, sysconf};

use crate::proc_table::{Proc, ProcTable};

pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_COLLECTION_ITEMS: usize = 256;
pub const MAX_JSON_NODES: usize = 50_000;
pub const MAX_JSON_DEPTH: usize = 24;

/// Strictly whitelisted multiplexer identity keys from `/proc/<pid>/environ`.
const MULTIPLEXER_ENV_KEYS: &[&str] = &[
    "HERDR_ENV",
    "HERDR_PANE_ID",
    "HERDR_WORKSPACE_ID",
    "HERDR_TAB_ID",
    "HERDR_SOCKET_PATH",
    "BOOMUX_SHELL_ID",
    "BOOMUX_WORKSPACE",
    "BOOMUX_SHELL_NAME",
    "BOOMUX_WORKSPACE_ID",
    "BOOMUX_RUN_ID",
    "TMUX",
    "TMUX_PANE",
    "CURSOR_AGENT_WORKER_EXTENSION",
];

/// Strictly whitelisted provider session-id keys (only ever read on non-headless
/// root agent PIDs; never on headless agents or descendant processes).
const SESSION_ENV_KEYS: &[&str] = &[
    "CLAUDE_SESSION_ID",
    "CODEX_SESSION_ID",
    "CODEX_THREAD_ID",
    "GROK_SESSION_ID",
    "GEMINI_SESSION_ID",
    "OPENCODE_SESSION_ID",
    "PI_SESSION_ID",
];

/// Parsed `/proc/<pid>/stat` fields needed for session and machine collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedStat {
    pub comm: String,
    pub state: char,
    pub ppid: i32,
    pub tty_nr: i32,
    pub cpu_ticks: u64,
    pub threads: u32,
    pub start_ticks: u64,
    pub rss_pages: u64,
}

/// Parse one `/proc/<pid>/stat` line (comm may contain spaces and parentheses).
pub fn parse_proc_stat(stat: &str) -> Option<ParsedStat> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = stat.get(open + 1..close)?.to_owned();
    let after = stat.get(close + 1..)?.strip_prefix(' ')?.trim_end();
    let f: Vec<&str> = after.split(' ').collect();
    if f.len() < 22 {
        return None;
    }
    let state = f[0].chars().next().unwrap_or('?');
    let ppid = f[1].parse::<i32>().ok()?;
    let tty_nr = f[4].parse::<i32>().unwrap_or(0);
    let utime = f[11].parse::<u64>().unwrap_or(0);
    let stime = f[12].parse::<u64>().unwrap_or(0);
    let threads = f[17].parse::<u32>().unwrap_or(0);
    let start_ticks = f[19].parse::<u64>().unwrap_or(0);
    let rss_pages = f[21].parse::<i64>().unwrap_or(0).max(0) as u64;
    Some(ParsedStat {
        comm,
        state,
        ppid,
        tty_nr,
        cpu_ticks: utime.saturating_add(stime),
        threads,
        start_ticks,
        rss_pages,
    })
}

/// System `CLK_TCK` (ticks per second, typically 100 on Linux).
pub fn system_clk_tck() -> u64 {
    sysconf(SysconfVar::CLK_TCK)
        .ok()
        .flatten()
        .filter(|&v| v > 0)
        .map(|v| v as u64)
        .unwrap_or(100)
}

/// System page size in bytes (typically 4096 on Linux).
pub fn system_page_size() -> u64 {
    sysconf(SysconfVar::PAGE_SIZE)
        .ok()
        .flatten()
        .filter(|&v| v > 0)
        .map(|v| v as u64)
        .unwrap_or(4096)
}

/// Fill a [`ProcTable`] from `/proc` in a single pass. Never reads `/proc/<pid>/environ`.
pub fn scan_proc_table() -> std::io::Result<ProcTable> {
    scan_proc_table_from(Path::new("/proc"))
}

/// Fill a [`ProcTable`] from an arbitrary procfs root (for testing).
pub fn scan_proc_table_from(proc_root: &Path) -> std::io::Result<ProcTable> {
    let clk_tck = system_clk_tck();
    let page_size = system_page_size();

    let uptime_secs = read_regular_file_limited(&proc_root.join("uptime"), 4096)
        .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);

    let boot_time_ms = read_regular_file_limited(&proc_root.join("stat"), 256 * 1024)
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("btime "))
                .and_then(|v| v.trim().parse::<i64>().ok())
        })
        .unwrap_or(0)
        .saturating_mul(1000);

    let mut procs = HashMap::new();
    let mut total_threads: u32 = 0;

    let entries = std::fs::read_dir(proc_root)?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name_str.parse::<i32>() else { continue };
        if pid <= 0 {
            continue;
        }

        let pid_dir = entry.path();
        let Some(stat_text) = read_regular_file_limited(&pid_dir.join("stat"), 64 * 1024) else {
            continue;
        };
        let Some(parsed) = parse_proc_stat(&stat_text) else {
            continue;
        };

        let cmd = read_regular_file_bytes_limited(&pid_dir.join("cmdline"), 256 * 1024, 75)
            .map(|bytes| {
                bytes
                    .split(|&b| b == 0)
                    .filter(|seg| !seg.is_empty())
                    .map(|seg| String::from_utf8_lossy(seg).into_owned())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let cwd = std::fs::read_link(pid_dir.join("cwd"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        let uid = std::fs::metadata(&pid_dir).map(|m| m.uid()).unwrap_or(0);

        total_threads = total_threads.saturating_add(parsed.threads);
        procs.insert(
            pid,
            Proc {
                pid,
                ppid: parsed.ppid,
                comm: parsed.comm,
                cmd,
                start_ticks: parsed.start_ticks,
                cwd,
                state: parsed.state,
                uid,
                threads: parsed.threads,
                cpu_ticks: parsed.cpu_ticks,
                rss: parsed.rss_pages.saturating_mul(page_size),
                tty_nr: parsed.tty_nr,
            },
        );
    }

    let mut table = ProcTable {
        procs,
        children: HashMap::new(),
        total_threads,
        clk_tck,
        uptime_secs,
        boot_time_ms,
    };
    table.index_children();
    Ok(table)
}

/// Read raw bytes from a regular file with `O_NOFOLLOW | O_NONBLOCK`, byte cap, and time cap.
/// Rejects symlinks, directories, FIFOs, sockets, and devices.
pub fn read_regular_file_bytes_limited(path: &Path, max_bytes: usize, max_ms: u64) -> Option<Vec<u8>> {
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
    let cap = (meta.len() as usize).min(64 * 1024);
    let mut out = Vec::with_capacity(cap);
    let mut buf = [0u8; 64 * 1024];
    loop {
        if started.elapsed().as_millis() > u128::from(max_ms) {
            return None;
        }
        let room = max_bytes.saturating_sub(out.len());
        let to_read = buf.len().min(room.saturating_add(1));
        match file.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                if out.len().saturating_add(n) > max_bytes {
                    return None;
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(out)
}

/// Read a UTF-8 regular file up to `max_bytes` with `O_NOFOLLOW | O_NONBLOCK` and 75 ms budget.
pub fn read_regular_file_limited(path: &Path, max_bytes: usize) -> Option<String> {
    let bytes = read_regular_file_bytes_limited(path, max_bytes, 75)?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Read the first `max_bytes` of a regular file (`O_NOFOLLOW | O_NONBLOCK`).
/// Returns `None` if unreadable, non-regular, symlink, or empty.
pub fn read_regular_file_head(path: &Path, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }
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
    let mut total = 0;
    while total < max_bytes {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    if total == 0 {
        return None;
    }
    buf.truncate(total);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Discard a truncated leading line from a tail read.
pub fn drop_partial_first_line(text: &str) -> &str {
    match text.find('\n') {
        Some(idx) => text.get(idx + 1..).unwrap_or(""),
        None => "",
    }
}

/// Read an append-only history/transcript file: whole file if `<= max_bytes`,
/// else the last `max_bytes` with the leading partial line dropped.
pub fn read_history_tail(path: &Path, max_bytes: usize) -> Option<String> {
    if let Some(whole) = read_regular_file_limited(path, max_bytes) {
        return Some(whole);
    }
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
    let mut out = Vec::with_capacity(max_bytes);
    let mut buf = [0u8; 64 * 1024];
    while out.len() < max_bytes {
        if started.elapsed().as_millis() > 150 {
            return None;
        }
        let room = max_bytes - out.len();
        let to_read = buf.len().min(room);
        match file.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    let raw = String::from_utf8_lossy(&out);
    Some(drop_partial_first_line(&raw).to_owned())
}

/// Check that a parsed JSON tree fits within node, depth, and width budgets.
pub fn structure_within_budget(value: &serde_json::Value, max_nodes: usize, max_depth: usize) -> bool {
    let mut stack = vec![(value, 0usize)];
    let mut nodes = 0usize;
    let max_width = MAX_COLLECTION_ITEMS * 8;
    while let Some((item, depth)) = stack.pop() {
        nodes += 1;
        if nodes > max_nodes || depth > max_depth {
            return false;
        }
        match item {
            serde_json::Value::Array(arr) => {
                if arr.len() > max_width {
                    return false;
                }
                for child in arr {
                    stack.push((child, depth + 1));
                }
            }
            serde_json::Value::Object(map) => {
                if map.len() > max_width {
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

/// Parse JSON with strict node count and nesting depth bounds.
pub fn parse_json_bounded(text: &str, max_nodes: usize, max_depth: usize) -> Option<serde_json::Value> {
    let val: serde_json::Value = serde_json::from_str(text).ok()?;
    structure_within_budget(&val, max_nodes, max_depth).then_some(val)
}

/// Filter NUL-separated `/proc/<pid>/environ` bytes to strictly whitelisted keys.
pub fn filter_environ_bytes(bytes: &[u8], include_session_keys: bool) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in bytes.split(|&b| b == 0) {
        let Some(eq) = entry.iter().position(|&b| b == b'=') else {
            continue;
        };
        let Ok(key) = std::str::from_utf8(&entry[..eq]) else {
            continue;
        };
        let allowed = MULTIPLEXER_ENV_KEYS.contains(&key)
            || (include_session_keys && SESSION_ENV_KEYS.contains(&key));
        if !allowed {
            continue;
        }
        let val = String::from_utf8_lossy(&entry[eq + 1..]).into_owned();
        out.push((key.to_owned(), val));
    }
    out
}

/// Filter a NUL-separated env string to strictly whitelisted keys (helper for tests).
pub fn parse_whitelisted_environ(raw: &str, include_session_keys: bool) -> Vec<(String, String)> {
    filter_environ_bytes(raw.as_bytes(), include_session_keys)
}

/// Read only whitelisted multiplexer identity variables from `/proc/<pid>/environ`.
/// Returns `(key, value)` pairs; never returns other variables.
pub fn multiplexer_environ(pid: i32) -> Vec<(String, String)> {
    multiplexer_environ_from(pid, Path::new("/proc"))
}

/// Read only whitelisted multiplexer variables from `<proc_root>/<pid>/environ`.
pub fn multiplexer_environ_from(pid: i32, proc_root: &Path) -> Vec<(String, String)> {
    if pid <= 0 {
        return Vec::new();
    }
    let path = proc_root.join(pid.to_string()).join("environ");
    let Some(bytes) = read_regular_file_bytes_limited(&path, 1024 * 1024, 75) else {
        return Vec::new();
    };
    filter_environ_bytes(&bytes, false)
}

/// Read whitelisted multiplexer + provider session-id variables for a non-headless root agent.
/// NEVER call this on headless agents (`codex exec`, `claude -p`) or descendant processes.
pub fn agent_whitelisted_environ(pid: i32, proc_root: &Path) -> Vec<(String, String)> {
    if pid <= 0 {
        return Vec::new();
    }
    let path = proc_root.join(pid.to_string()).join("environ");
    let Some(bytes) = read_regular_file_bytes_limited(&path, 1024 * 1024, 75) else {
        return Vec::new();
    };
    filter_environ_bytes(&bytes, true)
}

/// Look up the first value for `key` in a `(key, value)` slice.
pub fn env_value<'a>(env: &'a [(String, String)], key: &str) -> &'a str {
    env.iter()
        .find_map(|(k, v)| (k == key).then_some(v.as_str()))
        .unwrap_or("")
}

/// Thread-aware direct children of `pid` from `<proc_root>/<pid>/task/<tid>/children`.
pub fn child_pids(pid: i32, proc_root: &Path) -> Vec<i32> {
    if pid <= 0 {
        return Vec::new();
    }
    let task_dir = proc_root.join(pid.to_string()).join("task");
    let Ok(entries) = std::fs::read_dir(&task_dir) else {
        return Vec::new();
    };
    let mut tids: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    tids.sort();

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tid in tids {
        let p = task_dir.join(&tid).join("children");
        let Some(text) = read_regular_file_limited(&p, 256 * 1024) else {
            continue;
        };
        for tok in text.split_whitespace() {
            if let Ok(child) = tok.parse::<i32>()
                && child > 0
                && seen.insert(child)
            {
                out.push(child);
            }
        }
    }
    out
}

/// Read symlink targets of `<proc_root>/<pid>/fd/*`.
pub fn open_fd_targets(pid: i32, proc_root: &Path) -> Vec<String> {
    if pid <= 0 {
        return Vec::new();
    }
    let fd_dir = proc_root.join(pid.to_string()).join("fd");
    let Ok(entries) = std::fs::read_dir(&fd_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten().take(2048) {
        if let Ok(target) = std::fs::read_link(entry.path()) {
            out.push(target.to_string_lossy().into_owned());
        }
    }
    out
}

/// Walk ancestor PIDs starting at `pid` itself, stopping at PID 1 or on cycles.
pub fn ancestors(pid: i32, procs: &ProcTable) -> Vec<i32> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = pid;
    while cur > 1 && seen.insert(cur) {
        let Some(p) = procs.get(cur) else { break };
        out.push(p.pid);
        cur = p.ppid;
    }
    out
}

/// Stat-only modification time (epoch ms) of a regular file (does not follow symlinks).
/// Returns 0 if missing or not a regular file.
pub fn file_modified_at(path: &Path) -> i64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_file() {
        return 0;
    }
    let Ok(mtime) = meta.modified() else {
        return 0;
    };
    mtime
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Reject timestamps before 2000-01-01 or more than 60 s in the future.
pub fn plausible_timestamp(ts: i64, now: i64) -> bool {
    ts > 946_684_800_000 && ts <= now + 60_000
}

/// Check if an executable exists on `PATH` (without spawning a shell).
pub fn which(bin: &str) -> Option<PathBuf> {
    if bin.is_empty() || bin.contains('/') {
        let p = PathBuf::from(bin);
        return is_executable(&p).then_some(p);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn parse_stat_handles_parens_and_spaces_in_comm() {
        let line = "42 (Web Content (1)) S 10 42 42 34816 42 4194304 100 0 0 0 150 50 0 0 20 0 4 0 12345 1000000 512 18446744073709551615";
        let s = parse_proc_stat(line).unwrap();
        assert_eq!(s.comm, "Web Content (1)");
        assert_eq!(s.state, 'S');
        assert_eq!(s.ppid, 10);
        assert_eq!(s.tty_nr, 34816);
        assert_eq!(s.cpu_ticks, 200);
        assert_eq!(s.threads, 4);
        assert_eq!(s.start_ticks, 12345);
        assert_eq!(s.rss_pages, 512);

        // Multi-byte UTF-8 inside comm and right after ')' never panics
        let utf8_line = "42 (café—bot) S 10 42 42 0 42 0 0 0 0 0 1 2 0 0 20 0 1 0 100 0 10\n";
        let s2 = parse_proc_stat(utf8_line).unwrap();
        assert_eq!(s2.comm, "café—bot");
        assert_eq!(s2.rss_pages, 10);
        assert!(parse_proc_stat("42 (café—bot)é S 10").is_none());
    }

    #[test]
    fn read_regular_file_limited_rejects_symlinks_dirs_and_oversized() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target.txt");
        let link = tmp.path().join("link.txt");
        std::fs::write(&target, "bounded content").unwrap();
        symlink(&target, &link).unwrap();

        assert_eq!(read_regular_file_limited(&target, 64).as_deref(), Some("bounded content"));
        assert_eq!(read_regular_file_limited(&target, 4), None);
        assert_eq!(read_regular_file_limited(&link, 64), None);
        assert_eq!(read_regular_file_limited(tmp.path(), 64), None);
    }

    #[test]
    fn history_tail_and_drop_partial_first_line() {
        assert_eq!(drop_partial_first_line("mp\":1}\n{\"ok\":true}\n"), "{\"ok\":true}\n");
        assert_eq!(drop_partial_first_line("no newline at all"), "");

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("history.jsonl");
        let line = format!("{{\"timestamp\":1,\"display\":\"{}\"}}\n", "x".repeat(200));
        let mut text = String::new();
        while text.len() < 40 * 1024 {
            text.push_str(&line);
        }
        text.push_str("{\"timestamp\":2,\"display\":\"NEWEST\"}\n");
        std::fs::write(&path, &text).unwrap();

        assert_eq!(read_history_tail(&path, 8 * 1024 * 1024).unwrap().len(), text.len());
        let tail = read_history_tail(&path, 4 * 1024).unwrap();
        assert!(tail.contains("NEWEST"));
        assert!(tail.len() < text.len());
        for row in tail.lines().filter(|l| !l.is_empty()) {
            assert!(serde_json::from_str::<serde_json::Value>(row).is_ok());
        }
    }

    #[test]
    fn parse_json_bounded_enforces_depth_and_nodes() {
        let deep = format!("{}{}", "[".repeat(20), "0".to_string() + &"]".repeat(20));
        assert_eq!(parse_json_bounded(&deep, 100, 8), None);
        let wide = serde_json::to_string(&(0..50).collect::<Vec<_>>()).unwrap();
        assert_eq!(parse_json_bounded(&wide, 10, 8), None);
        let ok = parse_json_bounded(r#"{"ok":[1,2,3]}"#, 10, 8).unwrap();
        assert_eq!(ok["ok"][2], 3);
    }

    #[test]
    fn multiplexer_environ_filters_secrets() {
        let raw = b"SECRET_TOKEN=never\0AWS_SECRET_ACCESS_KEY=nope\0HERDR_ENV=1\0HERDR_PANE_ID=w1:p2\0CLAUDE_SESSION_ID=sess123456\0TMUX_PANE=%7\0";
        let mux = filter_environ_bytes(raw, false);
        assert_eq!(
            mux,
            vec![
                ("HERDR_ENV".into(), "1".into()),
                ("HERDR_PANE_ID".into(), "w1:p2".into()),
                ("TMUX_PANE".into(), "%7".into()),
            ]
        );
        let agent = filter_environ_bytes(raw, true);
        assert!(agent.iter().any(|(k, v)| k == "CLAUDE_SESSION_ID" && v == "sess123456"));
        assert!(!agent.iter().any(|(k, _)| k == "SECRET_TOKEN" || k == "AWS_SECRET_ACCESS_KEY"));
    }

    #[test]
    fn child_pids_reads_all_threads_deduped() {
        let tmp = tempfile::tempdir().unwrap();
        let t10 = tmp.path().join("10/task/10");
        let t11 = tmp.path().join("10/task/11");
        std::fs::create_dir_all(&t10).unwrap();
        std::fs::create_dir_all(&t11).unwrap();
        std::fs::write(t10.join("children"), "").unwrap();
        std::fs::write(t11.join("children"), "20 30 20").unwrap();
        assert_eq!(child_pids(10, tmp.path()), vec![20, 30]);
    }

    #[test]
    fn plausible_timestamp_bounds() {
        let stamp = 1_788_480_000_000i64; // 2026-09-04 UTC
        assert!(plausible_timestamp(stamp - 1000, stamp));
        assert!(plausible_timestamp(stamp + 30_000, stamp));
        assert!(!plausible_timestamp(stamp + 3_600_000, stamp));
        assert!(!plausible_timestamp(4_070_908_800_000, stamp)); // 2099
        assert!(!plausible_timestamp(0, stamp));
    }

    #[test]
    fn file_modified_at_stat_only_and_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("activity.jsonl");
        std::fs::write(&p, "not JSON").unwrap();
        assert!(file_modified_at(&p) > 0);
        assert_eq!(file_modified_at(&tmp.path().join("missing")), 0);
    }

    #[test]
    fn scan_proc_table_from_synthetic_procfs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("uptime"), "1234.56 4000.00\n").unwrap();
        std::fs::write(root.join("stat"), "cpu 1 2 3 4\nbtime 1700000000\n").unwrap();
        let workdir = root.join("workdir");
        std::fs::create_dir_all(&workdir).unwrap();

        let p10 = root.join("10");
        std::fs::create_dir_all(&p10).unwrap();
        std::fs::write(
            p10.join("stat"),
            "10 (claude) S 1 10 10 34816 10 0 0 0 0 0 120 30 0 0 20 0 3 0 500 0 256\n",
        )
        .unwrap();
        std::fs::write(p10.join("cmdline"), b"/usr/bin/claude\0--resume\0abc\0").unwrap();
        symlink(&workdir, p10.join("cwd")).unwrap();

        let p20 = root.join("20");
        std::fs::create_dir_all(&p20).unwrap();
        std::fs::write(
            p20.join("stat"),
            "20 (node) R 10 20 20 0 -1 0 0 0 0 0 10 5 0 0 20 0 2 0 600 0 64\n",
        )
        .unwrap();
        std::fs::write(p20.join("cmdline"), b"node\0worker.js\0").unwrap();

        let table = scan_proc_table_from(root).unwrap();
        assert_eq!(table.boot_time_ms, 1_700_000_000_000);
        assert!((table.uptime_secs - 1234.56).abs() < 1e-6);
        assert_eq!(table.total_threads, 5);
        let proc10 = table.get(10).unwrap();
        assert_eq!(proc10.comm, "claude");
        assert_eq!(proc10.cmd, vec!["/usr/bin/claude", "--resume", "abc"]);
        assert_eq!(proc10.cwd, workdir.to_string_lossy());
        assert_eq!(proc10.cpu_ticks, 150);
        assert_eq!(proc10.threads, 3);
        assert_eq!(proc10.start_ticks, 500);
        assert_eq!(proc10.rss, 256 * system_page_size());
        assert_eq!(table.children.get(&10), Some(&vec![20]));
    }

    #[test]
    fn scan_proc_table_on_live_linux_finds_self() {
        let table = scan_proc_table().unwrap();
        let me = std::process::id() as i32;
        let p = table.get(me).expect("current process must be in /proc");
        assert_eq!(p.pid, me);
        assert!(table.boot_time_ms > 0);
        assert!(table.uptime_secs > 0.0);
        assert!(table.clk_tck > 0);
        assert!(table.total_threads >= 1);
    }
}
