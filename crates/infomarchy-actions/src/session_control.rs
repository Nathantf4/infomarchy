//! Stop / end / resume / attach sessions, open project terminals & URLs, and
//! MPRIS media control (`stop-session.ts`, `resume-session.ts`,
//! `session-actions.ts`, `InfoModel.qml`). Every pid action re-verifies
//! `/proc/<pid>/stat` start time + argv via `pidcheck::same_process` first; no
//! shell is ever spawned with user-controlled strings.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use infomarchy_core::{ActionResult, MediaOp};
use nix::sys::signal::{self, Signal};
use nix::unistd::Pid;
use tokio::process::Command;

/// Shipped About-panel URLs (`InfoModel.qml`).
pub const REPO_URL: &str = "https://github.com/nixfred/infomarchy";
pub const AUTHOR_URL: &str = "https://nixfred.com";

const MAX_DIR_BYTES: usize = 4096;
const MAX_URL_BYTES: usize = 2048;
const CLAUDE_STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// Validate a session or Claude job ID (`^[A-Za-z0-9][A-Za-z0-9_-]{7,127}$`).
pub fn valid_session_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    (8..=128).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Trim and validate a Claude background job ID (`stop-session.ts` `validJobId`).
pub fn valid_job_id(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    valid_session_id(trimmed).then_some(trimmed)
}

/// Normalize a project working directory (`session-actions.ts`
/// `normalizeProjectDirectory`). Expands leading `~` / `~/` using `home`,
/// rejects relative paths, length > 4096, or `\0`/`\r`/`\n`. No `realpath` and
/// no existence check.
pub fn normalize_project_directory(value: &str, home: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_DIR_BYTES
        || trimmed.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n')
    {
        return None;
    }
    let expanded = if trimmed == "~" {
        home.to_owned()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else {
        trimmed.to_owned()
    };
    if !expanded.starts_with('/') || expanded.len() > MAX_DIR_BYTES {
        return None;
    }
    Some(expanded)
}

/// Build the provider-specific resume/attach CLI argv (`resume-session.ts`
/// `resumeAgentCommand`).
pub fn resume_agent_command(provider: &str, session_id: &str) -> Option<Vec<String>> {
    if !valid_session_id(session_id) {
        return None;
    }
    let id = session_id.to_owned();
    match provider.to_ascii_lowercase().as_str() {
        "codex" => Some(vec!["codex".into(), "resume".into(), id]),
        "claude" => Some(vec!["claude".into(), "--resume".into(), id]),
        "claude-attach" => Some(vec!["claude".into(), "attach".into(), id]),
        "grok" => Some(vec!["grok".into(), "--resume".into(), id]),
        "hermes" => Some(vec!["hermes".into(), "--resume".into(), id]),
        "opencode" => Some(vec!["opencode".into(), "--session".into(), id]),
        "pi" => Some(vec!["pi".into(), "--session".into(), id]),
        "cursor" => Some(vec!["cursor-agent".into(), "--resume".into(), id]),
        _ => None,
    }
}

/// Build `["uwsm-app", "--", "xdg-terminal-exec", ("--dir=...")?, ...agent]`
/// (`resume-session.ts` `terminalResumeCommand`). Invalid `cwd` omits `--dir`.
pub fn terminal_resume_command(
    provider: &str,
    session_id: &str,
    cwd: &str,
    home: &str,
) -> Option<Vec<String>> {
    let agent = resume_agent_command(provider, session_id)?;
    let mut cmd = vec!["uwsm-app".into(), "--".into(), "xdg-terminal-exec".into()];
    if let Some(dir) = normalize_project_directory(cwd, home) {
        cmd.push(format!("--dir={dir}"));
    }
    cmd.extend(agent);
    Some(cmd)
}

/// Build `["uwsm-app", "--", "xdg-terminal-exec", "--dir=<dir>"]`
/// (`session-actions.ts` `projectTerminalCommand`).
pub fn project_terminal_command(cwd: &str, home: &str) -> Option<Vec<String>> {
    let dir = normalize_project_directory(cwd, home)?;
    Some(vec!["uwsm-app".into(), "--".into(), "xdg-terminal-exec".into(), format!("--dir={dir}")])
}

/// True for the two About-panel URLs shipped by Infomarchy.
pub fn is_shipped_url(url: &str) -> bool {
    url == REPO_URL || url == AUTHOR_URL
}

/// Strict `http://` or `https://` URL validator for `xdg-open` (rejects
/// `file://`, `javascript:`, flags, control characters, whitespace, NUL).
pub fn valid_http_url(url: &str) -> Option<&str> {
    if url.is_empty() || url.len() > MAX_URL_BYTES {
        return None;
    }
    if url.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f || c.is_whitespace()) {
        return None;
    }
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.starts_with('.') || host.contains('@') {
        return None;
    }
    Some(url)
}

fn spawn_detached(argv: &[String]) -> std::io::Result<()> {
    let _ = spawn_detached_pid(argv)?;
    Ok(())
}

/// Spawn `argv` detached (never killed on drop) and reap it asynchronously on
/// the Tokio runtime once it exits so no zombie processes accumulate.
fn spawn_detached_pid(argv: &[String]) -> std::io::Result<Option<u32>> {
    let (prog, args) = argv
        .split_first()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty argv"))?;
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(false)
        .spawn()?;
    let pid = child.id();
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(pid)
}

/// Graceful stop for a background Claude daemon session (`claude stop <id>`).
pub async fn stop_claude_background(job_id: &str) -> ActionResult {
    let Some(id) = valid_job_id(job_id) else {
        return ActionResult::err("invalid claude job id");
    };
    let mut cmd = Command::new("claude");
    cmd.args(["stop", id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return ActionResult::err(format!("claude stop spawn failed: {e}")),
    };
    match tokio::time::timeout(CLAUDE_STOP_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => ActionResult::ok("stopped claude session"),
        Ok(Ok(status)) => ActionResult::err(format!("claude stop exited with {status}")),
        Ok(Err(e)) => ActionResult::err(format!("claude stop failed: {e}")),
        Err(_) => {
            // `stop-session.ts`: send SIGTERM after 15 s (never SIGKILL).
            if let Some(pid) = child.id().and_then(|p| i32::try_from(p).ok()) {
                let _ = signal::kill(Pid::from_raw(pid), Signal::SIGTERM);
            }
            let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
            ActionResult::err("claude stop timed out")
        }
    }
}

/// Attempt to look up a background Claude daemon job ID for `pid` via
/// `claude agents --json` when `pid` descends from `claude bg-pty-host`.
async fn lookup_claude_bg_job_id(pid: i32) -> Option<String> {
    let proc_root = Path::new("/proc");
    let ancestors = crate::pidcheck::process_ancestors_in(pid, proc_root);
    let has_bg_daemon = ancestors.iter().skip(1).any(|&anc| {
        let argv = crate::pidcheck::process_argv_in(anc, proc_root);
        let head = argv.first().map(String::as_str).unwrap_or("");
        head == "claude bg-pty-host"
            || head.ends_with("/claude bg-pty-host")
            || ((head == "claude" || head.ends_with("/claude"))
                && argv.get(1).map(String::as_str) == Some("bg-pty-host"))
    });
    if !has_bg_daemon {
        return None;
    }
    let out = tokio::time::timeout(
        Duration::from_secs(2),
        Command::new("claude")
            .args(["agents", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let list = val
        .as_array()
        .or_else(|| val.get("agents").and_then(|v| v.as_array()))?;
    for item in list {
        let item_pid = item.get("pid").and_then(|v| v.as_i64()).unwrap_or(0);
        if item_pid == i64::from(pid) {
            let candidate = item
                .get("id")
                .or_else(|| item.get("sessionId"))
                .or_else(|| item.get("session_id"))
                .and_then(|v| v.as_str())?;
            if let Some(id) = valid_job_id(candidate) {
                return Some(id.to_owned());
            }
        }
    }
    None
}

/// Send `SIGTERM` (never `SIGKILL`) to `pid` ONLY after re-verifying its
/// `/proc/<pid>/stat` start time and argv identity via
/// [`crate::pidcheck::same_process`].
pub fn term_verified_process(pid: i32, started_at: i64, provider: &str) -> ActionResult {
    term_verified_process_in(pid, started_at, provider, Path::new("/proc"))
}

/// Testable variant rooted at `proc_root`.
pub fn term_verified_process_in(
    pid: i32,
    started_at: i64,
    provider: &str,
    proc_root: &Path,
) -> ActionResult {
    if !crate::pidcheck::same_process_in(pid, started_at, provider, proc_root) {
        return ActionResult::err("refused: process identity or start time no longer matches");
    }
    match signal::kill(Pid::from_raw(pid), Signal::SIGTERM) {
        Ok(()) => ActionResult::ok(format!("sent SIGTERM to pid {pid}")),
        Err(e) => ActionResult::err(format!("SIGTERM failed: {e}")),
    }
}

/// Stop a live session: uses graceful `claude stop <id>` when `provider == "claude"`
/// and the process is a background daemon session with a known job ID; otherwise
/// sends verified `SIGTERM`. Never `SIGKILL`.
pub async fn stop(provider: &str, pid: i32, started_at: i64) -> ActionResult {
    if !crate::pidcheck::same_process(pid, started_at, provider) {
        return ActionResult::err("refused: process identity or start time no longer matches");
    }
    if provider.eq_ignore_ascii_case("claude")
        && let Some(job_id) = lookup_claude_bg_job_id(pid).await
    {
        return stop_claude_background(&job_id).await;
    }
    term_verified_process(pid, started_at, provider)
}

/// End a stale agent process with verified `SIGTERM` (never `SIGKILL`).
pub async fn end(provider: &str, pid: i32, started_at: i64) -> ActionResult {
    term_verified_process(pid, started_at, provider)
}

/// Resume a session in a new terminal (`resume-session.ts`).
pub async fn resume(provider: &str, session: &str, cwd: &str) -> ActionResult {
    let home = infomarchy_core::paths::home_dir().to_string_lossy().into_owned();
    let Some(argv) = terminal_resume_command(provider, session, cwd, &home) else {
        return ActionResult::err("unsupported provider or invalid session id");
    };
    match spawn_detached(&argv) {
        Ok(()) => ActionResult::ok(format!("resumed {provider} session")).navigated(),
        Err(e) => ActionResult::err(format!("resume spawn failed: {e}")),
    }
}

/// Attach a terminal to a running background Claude session (`claude attach <id>`).
pub async fn attach(attach_id: &str) -> ActionResult {
    attach_in_dir(attach_id, "").await
}

/// Attach a terminal to a running background Claude session in `cwd`.
pub async fn attach_in_dir(attach_id: &str, cwd: &str) -> ActionResult {
    let home = infomarchy_core::paths::home_dir().to_string_lossy().into_owned();
    let Some(argv) = terminal_resume_command("claude-attach", attach_id, cwd, &home) else {
        return ActionResult::err("invalid attach id");
    };
    match spawn_detached(&argv) {
        Ok(()) => ActionResult::ok("attached to background claude session").navigated(),
        Err(e) => ActionResult::err(format!("attach spawn failed: {e}")),
    }
}

/// Open a fresh terminal in a validated project directory (`session-actions.ts`).
pub async fn open_path(path: &str) -> ActionResult {
    let home = infomarchy_core::paths::home_dir().to_string_lossy().into_owned();
    let Some(argv) = project_terminal_command(path, &home) else {
        return ActionResult::err("invalid project directory");
    };
    match spawn_detached(&argv) {
        Ok(()) => ActionResult::ok("opened project terminal").navigated(),
        Err(e) => ActionResult::err(format!("open terminal failed: {e}")),
    }
}

/// Open an `http://` or `https://` URL via `xdg-open` (strict argv, no shell).
pub async fn open_url(url: &str) -> ActionResult {
    let Some(valid) = valid_http_url(url) else {
        return ActionResult::err("invalid or disallowed URL (http/https only)");
    };
    let argv = vec!["xdg-open".to_owned(), valid.to_owned()];
    match spawn_detached(&argv) {
        Ok(()) => ActionResult::ok("opened URL"),
        Err(e) => ActionResult::err(format!("xdg-open failed: {e}")),
    }
}

/// Select the preferred MPRIS D-Bus player name (`UI_SPEC.md` §5.12):
/// skip `org.mpris.MediaPlayer2.playerctld` when another player exists, and
/// prefer a `Playing` player over paused/stopped ones.
pub fn select_mpris_player(candidates: &[(String, String)]) -> Option<&str> {
    let non_proxy: Vec<_> = candidates
        .iter()
        .filter(|(name, _)| name != "org.mpris.MediaPlayer2.playerctld")
        .collect();
    let pool: Vec<&(String, String)> =
        if non_proxy.is_empty() { candidates.iter().collect() } else { non_proxy };
    pool.iter()
        .find(|(_, status)| status.eq_ignore_ascii_case("Playing"))
        .or_else(|| pool.first())
        .map(|(name, _)| name.as_str())
}

/// Send `PlayPause`, `Next`, or `Previous` to the active MPRIS player over the
/// session D-Bus (`zbus`).
pub async fn media_control(op: MediaOp) -> ActionResult {
    let method = match op {
        MediaOp::PlayPause => "PlayPause",
        MediaOp::Next => "Next",
        MediaOp::Previous => "Previous",
    };

    let fut = async {
        let conn = zbus::Connection::session().await?;
        let dbus_proxy = zbus::fdo::DBusProxy::new(&conn).await?;
        let names = dbus_proxy.list_names().await?;
        let mpris_names: Vec<String> = names
            .into_iter()
            .map(|n| n.to_string())
            .filter(|n| n.starts_with("org.mpris.MediaPlayer2."))
            .collect();
        if mpris_names.is_empty() {
            anyhow::bail!("no MPRIS media player running");
        }

        let mut candidates = Vec::with_capacity(mpris_names.len());
        for name in mpris_names {
            let status = match zbus::Proxy::new(
                &conn,
                name.as_str(),
                "/org/mpris/MediaPlayer2",
                "org.mpris.MediaPlayer2.Player",
            )
            .await
            {
                Ok(p) => p.get_property::<String>("PlaybackStatus").await.unwrap_or_default(),
                Err(_) => String::new(),
            };
            candidates.push((name, status));
        }

        let target = select_mpris_player(&candidates)
            .ok_or_else(|| anyhow::anyhow!("no MPRIS media player available"))?;
        let proxy = zbus::Proxy::new(
            &conn,
            target,
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
        )
        .await?;
        let _: () = proxy.call(method, &()).await?;
        Ok::<_, anyhow::Error>(target.to_owned())
    };

    match tokio::time::timeout(Duration::from_secs(3), fut).await {
        Ok(Ok(player)) => ActionResult::ok(format!("media {method} -> {player}")),
        Ok(Err(e)) => ActionResult::err(format!("media control failed: {e}")),
        Err(_) => ActionResult::err("media control timed out"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn resume_agent_commands_for_all_supported_providers() {
        // Test invariants #59, #60, #63
        assert_eq!(resume_agent_command("codex", "session-123").unwrap(), ["codex", "resume", "session-123"]);
        assert_eq!(resume_agent_command("claude", "session-123").unwrap(), ["claude", "--resume", "session-123"]);
        assert_eq!(resume_agent_command("grok", "session-123").unwrap(), ["grok", "--resume", "session-123"]);
        assert_eq!(resume_agent_command("hermes", "session-123").unwrap(), ["hermes", "--resume", "session-123"]);
        assert_eq!(resume_agent_command("opencode", "session-123").unwrap(), ["opencode", "--session", "session-123"]);
        assert_eq!(
            resume_agent_command("pi", "01a079f4-d5cd-7401-b539-8d9e6d780c9f").unwrap(),
            ["pi", "--session", "01a079f4-d5cd-7401-b539-8d9e6d780c9f"]
        );
        assert_eq!(
            resume_agent_command("cursor", "session-123").unwrap(),
            ["cursor-agent", "--resume", "session-123"]
        );
        assert_eq!(
            resume_agent_command("claude-attach", "2f866b35-c6d5-4204-a546-7d13608ae3ce").unwrap(),
            ["claude", "attach", "2f866b35-c6d5-4204-a546-7d13608ae3ce"]
        );
        assert_eq!(resume_agent_command("claude-attach", "short"), None);

        assert!(!valid_session_id("../bad;command"));
        assert_eq!(resume_agent_command("gemini", "session-123"), None);
        assert_eq!(resume_agent_command("codex", "../bad;command"), None);
    }

    #[test]
    fn terminal_resume_and_project_commands() {
        // Test invariants #61, #62, #64, #65, #66
        assert_eq!(
            terminal_resume_command("opencode", "ses_12345678", "~/Work folder", "/home/tester")
                .unwrap(),
            [
                "uwsm-app",
                "--",
                "xdg-terminal-exec",
                "--dir=/home/tester/Work folder",
                "opencode",
                "--session",
                "ses_12345678",
            ]
        );
        assert_eq!(
            terminal_resume_command("opencode", "ses_12345678", "relative/path", "/home/tester")
                .unwrap(),
            ["uwsm-app", "--", "xdg-terminal-exec", "opencode", "--session", "ses_12345678"]
        );
        assert_eq!(
            terminal_resume_command(
                "opencode",
                "ses_12345678",
                "/tmp/project\n--bad",
                "/home/tester"
            )
            .unwrap(),
            ["uwsm-app", "--", "xdg-terminal-exec", "opencode", "--session", "ses_12345678"]
        );

        assert_eq!(
            project_terminal_command("~/Work folder", "/home/tester").unwrap(),
            ["uwsm-app", "--", "xdg-terminal-exec", "--dir=/home/tester/Work folder"]
        );
        assert_eq!(
            project_terminal_command("/tmp/a project", "/home/tester").unwrap(),
            ["uwsm-app", "--", "xdg-terminal-exec", "--dir=/tmp/a project"]
        );
        assert_eq!(normalize_project_directory("relative/path", "/home/tester"), None);
        assert_eq!(normalize_project_directory("/tmp/project\n--bad", "/home/tester"), None);
        assert_eq!(project_terminal_command("", "/home/tester"), None);
    }

    #[test]
    fn job_id_and_url_validation() {
        // Test invariant #67
        assert_eq!(valid_job_id("2f866b35"), Some("2f866b35"));
        assert_eq!(
            valid_job_id("2f866b35-c6d5-4204-a546-7d13608ae3ce"),
            Some("2f866b35-c6d5-4204-a546-7d13608ae3ce")
        );
        assert_eq!(valid_job_id("short"), None);
        assert_eq!(valid_job_id("2f866b35; rm -rf /"), None);
        assert_eq!(valid_job_id(""), None);

        assert_eq!(valid_http_url(REPO_URL), Some(REPO_URL));
        assert_eq!(valid_http_url(AUTHOR_URL), Some(AUTHOR_URL));
        assert!(is_shipped_url(REPO_URL));
        assert_eq!(valid_http_url("file:///etc/passwd"), None);
        assert_eq!(valid_http_url("javascript:alert(1)"), None);
        assert_eq!(valid_http_url("https://example.com/a b"), None);
        assert_eq!(valid_http_url("https://user:pass@example.com"), None);
        assert_eq!(valid_http_url("--help"), None);
    }

    #[test]
    fn term_verified_process_sends_sigterm_only_on_match() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("claude");
        symlink("/bin/sleep", &fake).unwrap();

        let mut child = std::process::Command::new(&fake)
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        std::thread::sleep(Duration::from_millis(120));

        let start = crate::pidcheck::process_start_ms(pid).unwrap();
        // Wrong provider or wrong start time must refuse WITHOUT signalling
        assert!(!term_verified_process(pid, start - 60_000, "claude").ok);
        assert!(!term_verified_process(pid, start, "codex").ok);
        assert!(child.try_wait().unwrap().is_none(), "child must still be alive after refusal");

        // Matching start time + provider sends SIGTERM (signal 15)
        let res = term_verified_process(pid, start, "claude");
        assert!(res.ok, "expected ok: {}", res.message);
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), Some(15), "must terminate via SIGTERM, never SIGKILL");
    }

    #[test]
    fn select_mpris_player_prefers_playing_and_skips_playerctld() {
        let c = vec![
            ("org.mpris.MediaPlayer2.playerctld".into(), "Playing".into()),
            ("org.mpris.MediaPlayer2.firefox".into(), "Paused".into()),
            ("org.mpris.MediaPlayer2.spotify".into(), "Playing".into()),
        ];
        assert_eq!(select_mpris_player(&c), Some("org.mpris.MediaPlayer2.spotify"));

        let only_proxy = vec![("org.mpris.MediaPlayer2.playerctld".into(), "Paused".into())];
        assert_eq!(select_mpris_player(&only_proxy), Some("org.mpris.MediaPlayer2.playerctld"));
    }

    #[tokio::test]
    async fn spawn_detached_reaps_exited_child_without_leaving_zombie() {
        let started = std::time::Instant::now();
        let pid = spawn_detached_pid(&["/bin/sleep".into(), "0.1".into()])
            .expect("spawn /bin/sleep")
            .expect("child pid");
        // Detached spawn must return immediately without waiting for the child.
        assert!(started.elapsed() < Duration::from_millis(500));

        // Once the child exits, the background reaper must reap it so `/proc/<pid>/stat`
        // disappears rather than lingering in zombie ('Z') state.
        let stat_path = Path::new("/proc").join(pid.to_string()).join("stat");
        let mut reaped = false;
        for _ in 0..40 {
            match std::fs::read_to_string(&stat_path) {
                Err(_) => {
                    reaped = true;
                    break;
                }
                Ok(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        assert!(reaped, "detached child pid {pid} was not reaped (zombie leaked)");
    }
}
