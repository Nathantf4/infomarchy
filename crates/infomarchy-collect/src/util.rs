//! Shared helpers ported from collector.ts (`run`, `read`, `parseJsonBounded`,
//! `writePrivateStateFile`). **Frozen interface** (architect) — implemented
//! here so neither collector group has to touch it.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::process::Command;

use crate::{CollectError, Result};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Default subprocess deadline (collector.ts `run(argv, 1500)`).
pub const DEFAULT_CMD_TIMEOUT: Duration = Duration::from_millis(1500);
/// Max stdout captured from a subprocess.
pub const MAX_CMD_OUTPUT: usize = 4 * 1024 * 1024;

/// Run `argv` (no shell) with a hard deadline; returns stdout on exit 0.
/// The child is killed on timeout (`kill_on_drop`).
pub async fn run_cmd(argv: &[&str], timeout: Duration) -> Result<String> {
    let (prog, args) = argv.split_first().ok_or_else(|| CollectError::Other("empty argv".into()))?;
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| CollectError::Timeout(timeout))??;
    if !out.status.success() {
        return Err(CollectError::Command { cmd: (*prog).to_owned(), reason: format!("exit {}", out.status) });
    }
    let mut stdout = out.stdout;
    stdout.truncate(MAX_CMD_OUTPUT);
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

/// Read at most `limit` bytes of a file as UTF-8 (lossy). `None` if missing
/// or larger than `limit` (collector.ts `read(path, limit)`).
pub fn read_bounded(path: &Path, limit: u64) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > limit {
        return None;
    }
    std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Read the last `max_bytes` of a file (transcript tails), starting at a line
/// boundary when the file was cut.
pub fn read_tail(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(max_bytes);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    f.read_to_end(&mut buf).ok()?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0
        && let Some(nl) = text.find('\n')
    {
        text.drain(..=nl);
    }
    Some(text)
}

/// Parse JSON only if it is within `max_bytes` (and is valid).
pub fn parse_json_bounded(text: &str, max_bytes: usize) -> Option<serde_json::Value> {
    (text.len() <= max_bytes).then(|| serde_json::from_str(text).ok()).flatten()
}

/// Atomically write a private (0600) state file: temp file in the same dir,
/// fsync, rename. Creates `dir` with 0700 if needed.
pub fn write_private_state_file(dir: &Path, name: &str, text: &str) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if !dir.exists() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, dir.join(name)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_write_is_0600_and_atomic() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("state");
        write_private_state_file(&dir, "x.json", "{}").unwrap();
        write_private_state_file(&dir, "x.json", "{\"a\":1}").unwrap();
        let p = dir.join("x.json");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\"a\":1}");
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(read_bounded(&p, 2), None);
        assert_eq!(parse_json_bounded("{\"a\":1}", 3), None);
    }

    #[test]
    fn tail_starts_on_line_boundary() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        std::fs::write(&p, "aaaa\nbbbb\ncccc\n").unwrap();
        assert_eq!(read_tail(&p, 7).unwrap(), "cccc\n");
    }

    #[tokio::test]
    async fn run_cmd_deadline() {
        assert_eq!(run_cmd(&["echo", "hi"], DEFAULT_CMD_TIMEOUT).await.unwrap(), "hi\n");
        assert!(matches!(run_cmd(&["sleep", "5"], Duration::from_millis(50)).await, Err(CollectError::Timeout(_))));
    }
}
