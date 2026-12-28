//! Re-verify a target before acting: the pid still exists, its
//! `/proc/<pid>/stat` start time matches `started_at` (100 Hz ticks
//! assumption from the TS code), and its argv still names the provider.

use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Maximum clock-jitter tolerance between snapshot `startedAt` and `/proc/<pid>/stat`
/// start time (matches `stop-session.ts` `START_TOLERANCE_MS`).
pub const START_TOLERANCE_MS: i64 = 2500;

/// Maximum bytes read from `/proc/<pid>/environ` when extracting whitelisted keys.
const MAX_ENVIRON_BYTES: usize = 256 * 1024;

/// Maximum ancestor hops when walking `/proc/<pid>/stat` ppid chain.
const MAX_ANCESTOR_DEPTH: usize = 64;

/// All recognized agent binary stems (`stop-session.ts` `AGENT_BINARY` plus
/// local/extended providers supported by Infomarchy).
const ALL_AGENT_BINS: &[&str] = &[
    "claude",
    "codex",
    "grok",
    "gemini",
    "hermes",
    "opencode",
    "aider",
    "copilot",
    "ollama",
    "pi",
    "cursor-agent",
    "cursor",
    "agy",
    "antigravity",
    "kimi",
    "muse",
];

/// Read `/proc/<pid>/stat` + `/proc/stat` `btime` and compute process start time
/// in Unix epoch milliseconds (hard-coded 100 Hz ticks, matching `stop-session.ts`).
pub fn process_start_ms(pid: i32) -> Option<i64> {
    process_start_ms_in(pid, Path::new("/proc"))
}

/// Testable variant of [`process_start_ms`] rooted at `proc_root`.
pub fn process_start_ms_in(pid: i32, proc_root: &Path) -> Option<i64> {
    if pid <= 0 {
        return None;
    }
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    let rparen = stat.rfind(')')?;
    let rest = stat.get(rparen + 2..)?;
    let starttime_ticks: u64 = rest.split(' ').nth(19)?.trim().parse().ok()?;

    let proc_stat = std::fs::read_to_string(proc_root.join("stat")).ok()?;
    let btime_sec: u64 = proc_stat
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|s| s.parse().ok())?;

    // (btime + starttime / 100) * 1000 == btime * 1000 + starttime * 10
    let ms = btime_sec.checked_mul(1000)?.checked_add(starttime_ticks.checked_mul(10)?)?;
    i64::try_from(ms).ok()
}

/// Read `/proc/<pid>/cmdline` split on NUL bytes, dropping empty parts.
pub fn process_argv(pid: i32) -> Vec<String> {
    process_argv_in(pid, Path::new("/proc"))
}

/// Testable variant of [`process_argv`] rooted at `proc_root`.
pub fn process_argv_in(pid: i32, proc_root: &Path) -> Vec<String> {
    if pid <= 0 {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(proc_root.join(pid.to_string()).join("cmdline")) else {
        return Vec::new();
    };
    bytes
        .split(|&b| b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

/// Read `/proc/<pid>/comm` trimmed.
pub fn process_comm_in(pid: i32, proc_root: &Path) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    let raw = std::fs::read_to_string(proc_root.join(pid.to_string()).join("comm")).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Read parent PID (ppid) from `/proc/<pid>/stat`.
pub fn process_ppid_in(pid: i32, proc_root: &Path) -> Option<i32> {
    if pid <= 1 {
        return None;
    }
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    let rparen = stat.rfind(')')?;
    let rest = stat.get(rparen + 2..)?;
    // After ") ": field 0 is state, field 1 is ppid.
    rest.split(' ').nth(1)?.trim().parse::<i32>().ok().filter(|&p| p > 0)
}

/// Walk the `/proc/<pid>` parent chain starting at `pid` (bounded & cycle-safe).
pub fn process_ancestors_in(pid: i32, proc_root: &Path) -> Vec<i32> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = pid;
    while cur > 1 && chain.len() < MAX_ANCESTOR_DEPTH && seen.insert(cur) {
        chain.push(cur);
        match process_ppid_in(cur, proc_root) {
            Some(parent) if parent > 1 => cur = parent,
            _ => break,
        }
    }
    chain
}

/// True if `argv` looks like a headless one-shot invocation (`claude -p|--print`,
/// `codex exec`). Headless agent `/proc/<pid>/environ` must never be read.
pub fn is_headless_argv(argv: &[String]) -> bool {
    let Some(first) = argv.first() else {
        return false;
    };
    let stem = binary_stem(first);
    let rest = &argv[1..];
    match stem {
        "claude" => rest.iter().any(|a| a == "-p" || a == "--print"),
        "codex" => rest.first().is_some_and(|a| a == "exec"),
        _ => false,
    }
}

/// Read ONLY explicitly whitelisted keys from `/proc/<pid>/environ`.
/// Never returns, copies, or inspects any non-whitelisted variable (which may
/// contain API keys or credentials). Refuses headless agent processes.
pub fn read_whitelisted_env_in(
    pid: i32,
    proc_root: &Path,
    whitelist: &[&str],
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if pid <= 1 || whitelist.is_empty() {
        return out;
    }
    let argv = process_argv_in(pid, proc_root);
    if is_headless_argv(&argv) {
        return out;
    }
    let path = proc_root.join(pid.to_string()).join("environ");
    let Ok(mut file) = std::fs::File::open(path) else {
        return out;
    };
    use std::io::Read;
    let mut buf = Vec::new();
    let _ = file.by_ref().take(MAX_ENVIRON_BYTES as u64).read_to_end(&mut buf);
    for entry in buf.split(|&b| b == 0) {
        let Some(eq) = entry.iter().position(|&b| b == b'=') else {
            continue;
        };
        let Ok(key) = std::str::from_utf8(&entry[..eq]) else {
            continue;
        };
        if whitelist.contains(&key) {
            let val = String::from_utf8_lossy(&entry[eq + 1..]).into_owned();
            out.insert(key.to_owned(), val);
        }
    }
    out
}

fn binary_stem(arg: &str) -> &str {
    let base = arg.rsplit('/').next().unwrap_or(arg);
    for ext in [".js", ".mjs", ".cjs", ".py"] {
        if let Some(stripped) = base.strip_suffix(ext) {
            return stripped;
        }
    }
    base
}

fn allowed_bins_for_provider(provider: &str) -> Option<&'static [&'static str]> {
    let p = provider.trim().to_ascii_lowercase();
    match p.as_str() {
        "" => Some(ALL_AGENT_BINS),
        "claude" => Some(&["claude"]),
        "codex" => Some(&["codex"]),
        "grok" | "grok-bot" | "grokbot" => Some(&["grok"]),
        "gemini" => Some(&["gemini"]),
        "hermes" => Some(&["hermes"]),
        "opencode" => Some(&["opencode"]),
        "aider" => Some(&["aider"]),
        "copilot" => Some(&["copilot"]),
        "ollama" => Some(&["ollama"]),
        "pi" => Some(&["pi"]),
        "cursor" => Some(&["cursor-agent", "cursor"]),
        "antigravity" | "agy" => Some(&["agy", "antigravity"]),
        "kimi" => Some(&["kimi"]),
        "muse" => Some(&["muse"]),
        _ => None,
    }
}

fn arg_matches_allowed(arg: &str, allowed: &[&str]) -> bool {
    if arg.is_empty() {
        return false;
    }
    // Special case: Claude Code background daemon sets process title `claude bg-pty-host`.
    if allowed.contains(&"claude")
        && (arg == "claude bg-pty-host" || arg.ends_with("/claude bg-pty-host"))
    {
        return true;
    }
    let stem = binary_stem(arg);
    allowed.contains(&stem)
}

/// True when `argv[0]` or `argv[1]` identifies an agent binary compatible with
/// `provider` (or any known agent binary if `provider` is empty).
pub fn argv_matches_provider(argv: &[String], provider: &str) -> bool {
    let Some(allowed) = allowed_bins_for_provider(provider) else {
        return false;
    };
    let first = argv.first().is_some_and(|a| arg_matches_allowed(a, allowed));
    let second = argv.get(1).is_some_and(|a| arg_matches_allowed(a, allowed));
    first || second
}

/// True when `pid` is still the same process the snapshot saw:
/// 1. `pid > 1` and `started_at_ms > 0`
/// 2. `/proc/<pid>/stat` start time matches `started_at_ms` within 2500 ms
/// 3. `/proc/<pid>/cmdline` argv[0] or argv[1] matches `provider` (or any
///    known agent binary when `provider` is empty).
pub fn same_process(pid: i32, started_at_ms: i64, provider: &str) -> bool {
    same_process_in(pid, started_at_ms, provider, Path::new("/proc"))
}

/// Convenience wrapper equivalent to `same_process(pid, started_at_ms, "")`
/// (matching `stop-session.ts` `sameProcess(pid, startedAtMs)`).
pub fn same_agent_process(pid: i32, started_at_ms: i64) -> bool {
    same_process(pid, started_at_ms, "")
}

/// Testable variant of [`same_process`] rooted at `proc_root`.
pub fn same_process_in(pid: i32, started_at_ms: i64, provider: &str, proc_root: &Path) -> bool {
    if pid <= 1 || started_at_ms <= 0 {
        return false;
    }
    let Some(start) = process_start_ms_in(pid, proc_root) else {
        return false;
    };
    if (start - started_at_ms).abs() > START_TOLERANCE_MS {
        return false;
    }
    let argv = process_argv_in(pid, proc_root);
    argv_matches_provider(&argv, provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn real_agent_child_verifies_and_rejects_mismatch() {
        // Test invariant #68: a child running a symlinked /bin/sleep named `claude`
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("claude");
        symlink("/bin/sleep", &fake).unwrap();

        let mut child = std::process::Command::new(&fake)
            .arg("30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;

        // Give the kernel a moment to exec the child image.
        std::thread::sleep(std::time::Duration::from_millis(120));

        let start = process_start_ms(pid).expect("process_start_ms should read live child");
        assert!(start > 0);
        assert!(same_process(pid, start, "claude"));
        assert!(same_agent_process(pid, start));
        // Wrong provider rejected
        assert!(!same_process(pid, start, "codex"));
        // Wrong start time (reused pid) rejected
        assert!(!same_process(pid, start - 60_000, "claude"));
        assert!(!same_agent_process(pid, start - 60_000));
        // Non-existent pid & PID 1 rejected
        assert!(!same_process(999_999_999, start, "claude"));
        assert!(!same_process(1, start, "claude"));
        assert!(!same_process(0, start, "claude"));
        assert!(!same_process(-5, start, "claude"));

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn non_agent_process_is_refused_even_with_matching_start() {
        // Test invariant #69: plain `sleep 30` child refused
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        std::thread::sleep(std::time::Duration::from_millis(120));

        let start = process_start_ms(pid).expect("process_start_ms should read live sleep");
        assert!(!same_agent_process(pid, start));
        assert!(!same_process(pid, start, "claude"));

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn synthetic_proc_handles_parens_in_comm_and_script_argv1() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("stat"), "cpu 1 2 3\nbtime 1700000000\n").unwrap();
        let pdir = root.path().join("4242");
        std::fs::create_dir(&pdir).unwrap();
        // comm has spaces and parentheses; field 19 after ") " is 500 ticks (= 5000 ms).
        let mut fields = vec!["S", "100"];
        fields.extend(std::iter::repeat_n("0", 17));
        fields.push("500"); // index 19 = starttime
        let stat_line = format!("4242 (node (claude) worker) {}\n", fields.join(" "));
        std::fs::write(pdir.join("stat"), stat_line).unwrap();
        std::fs::write(pdir.join("cmdline"), b"/usr/bin/node\0/opt/tools/codex.mjs\0--chat\0").unwrap();

        let expected = 1_700_000_000_000_i64 + 5_000;
        assert_eq!(process_start_ms_in(4242, root.path()), Some(expected));
        assert_eq!(process_ppid_in(4242, root.path()), Some(100));
        assert!(same_process_in(4242, expected, "codex", root.path()));
        assert!(same_process_in(4242, expected + 2500, "codex", root.path()));
        assert!(!same_process_in(4242, expected + 2501, "codex", root.path()));
        assert!(!same_process_in(4242, expected, "claude", root.path()));
    }

    #[test]
    fn whitelisted_env_never_leaks_secrets_and_skips_headless() {
        let root = tempfile::tempdir().unwrap();
        let pdir = root.path().join("500");
        std::fs::create_dir(&pdir).unwrap();
        std::fs::write(pdir.join("cmdline"), b"claude\0--resume\0abc\0").unwrap();
        std::fs::write(
            pdir.join("environ"),
            b"ANTHROPIC_API_KEY=sk-ant-secret\0HERDR_ENV=1\0HERDR_PANE_ID=w1:p2\0",
        )
        .unwrap();

        let env = read_whitelisted_env_in(500, root.path(), &["HERDR_ENV", "HERDR_PANE_ID"]);
        assert_eq!(env.get("HERDR_ENV").map(String::as_str), Some("1"));
        assert_eq!(env.get("HERDR_PANE_ID").map(String::as_str), Some("w1:p2"));
        assert!(!env.contains_key("ANTHROPIC_API_KEY"));

        // Headless agent (`claude -p`): environ must not be read at all.
        let hdir = root.path().join("501");
        std::fs::create_dir(&hdir).unwrap();
        std::fs::write(hdir.join("cmdline"), b"claude\0-p\0hello\0").unwrap();
        std::fs::write(hdir.join("environ"), b"HERDR_ENV=1\0HERDR_PANE_ID=w1:p2\0").unwrap();
        let henv = read_whitelisted_env_in(501, root.path(), &["HERDR_ENV", "HERDR_PANE_ID"]);
        assert!(henv.is_empty());
    }
}
