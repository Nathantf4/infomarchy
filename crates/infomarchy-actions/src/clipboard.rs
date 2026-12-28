//! `copy-text.ts`: `wl-copy` with bounded stdin (no argv exposure).

use std::ffi::OsStr;
use std::process::Stdio;
use std::time::Duration;

use infomarchy_core::ActionResult;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// Hard byte ceiling for clipboard payload.
pub const MAX_COPY_BYTES: usize = 256 * 1024;
/// Character limit matching `copy-text.ts` / `InfoModel.qml` (UTF-16 code units).
pub const MAX_CLIPBOARD_CHARS: usize = 10_000;
/// Maximum byte length of one newline-delimited JSON clipboard frame.
pub const MAX_CLIPBOARD_FRAME_BYTES: usize = 64 * 1024;
/// Maximum time to wait for `wl-copy` to accept stdin and exit.
pub const COPY_TIMEOUT: Duration = Duration::from_secs(5);

/// Validate raw text destined for the Wayland clipboard.
pub fn validate_clipboard_text(text: &str) -> Result<(), &'static str> {
    if text.is_empty() {
        return Err("clipboard text is empty");
    }
    if text.len() > MAX_COPY_BYTES {
        return Err("clipboard text exceeds byte limit");
    }
    if text.encode_utf16().count() > MAX_CLIPBOARD_CHARS {
        return Err("clipboard text exceeds 10000 characters");
    }
    if text.contains('\0') {
        return Err("clipboard text contains NUL byte");
    }
    Ok(())
}

/// Decode a single bounded JSON-string clipboard frame (`copy-text.ts`
/// `decodeClipboardFrame`).
pub fn decode_clipboard_frame(frame: &[u8]) -> Option<String> {
    if frame.is_empty() || frame.len() > MAX_CLIPBOARD_FRAME_BYTES {
        return None;
    }
    let utf8 = std::str::from_utf8(frame).ok()?;
    let value: serde_json::Value = serde_json::from_str(utf8).ok()?;
    let text = value.as_str()?;
    validate_clipboard_text(text).ok()?;
    Some(text.to_owned())
}

/// Read one newline-terminated clipboard frame from `reader` (bounded to
/// [`MAX_CLIPBOARD_FRAME_BYTES`]; EOF before `\n` is rejected).
pub async fn read_clipboard_frame<R: AsyncRead + Unpin>(mut reader: R) -> Option<String> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = reader.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None; // EOF before newline
        }
        for &b in &chunk[..n] {
            if b == b'\n' {
                return decode_clipboard_frame(&bytes);
            }
            bytes.push(b);
            if bytes.len() > MAX_CLIPBOARD_FRAME_BYTES {
                return None;
            }
        }
    }
}

/// Copy `text` to the Wayland clipboard via `wl-copy` stdin (never argv).
pub async fn copy_text(text: &str) -> ActionResult {
    copy_text_with_bin(text, OsStr::new("wl-copy"), None, COPY_TIMEOUT).await
}

/// Internal testable implementation that spawns `bin` with zero extra arguments
/// and streams `text` strictly over stdin.
pub async fn copy_text_with_bin(
    text: &str,
    bin: &OsStr,
    extra_env: Option<&[(&str, &str)]>,
    timeout: Duration,
) -> ActionResult {
    if let Err(msg) = validate_clipboard_text(text) {
        return ActionResult::err(msg);
    }

    let mut cmd = Command::new(bin);
    // CRITICAL SECURITY INVARIANT: pass NO arguments — text goes ONLY on stdin
    // so secrets/prompts never appear in `/proc/<pid>/cmdline`.
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(vars) = extra_env {
        for (k, v) in vars {
            cmd.env(k, v);
        }
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return ActionResult::err(format!("wl-copy spawn failed: {e}")),
    };

    let mut stdin = match child.stdin.take() {
        Some(s) => s,
        None => return ActionResult::err("wl-copy stdin unavailable"),
    };

    let bytes = text.as_bytes().to_vec();
    let run = async {
        stdin.write_all(&bytes).await?;
        stdin.shutdown().await?;
        drop(stdin);
        child.wait().await
    };

    match tokio::time::timeout(timeout, run).await {
        Ok(Ok(status)) if status.success() => ActionResult::ok("copied to clipboard"),
        Ok(Ok(status)) => ActionResult::err(format!("wl-copy exited with {status}")),
        Ok(Err(e)) => ActionResult::err(format!("wl-copy failed: {e}")),
        Err(_) => {
            crate::preview::terminate_child(&mut child, Duration::from_millis(250)).await;
            ActionResult::err("wl-copy timed out")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn decode_clipboard_frame_invariants() {
        // Test invariant #70
        let ok_frame = serde_json::to_vec("line one\nline two").unwrap();
        assert_eq!(decode_clipboard_frame(&ok_frame).as_deref(), Some("line one\nline two"));

        let nul_frame = serde_json::to_vec("bad\0text").unwrap();
        assert_eq!(decode_clipboard_frame(&nul_frame), None);

        let oversized = vec![0u8; MAX_CLIPBOARD_FRAME_BYTES + 1];
        assert_eq!(decode_clipboard_frame(&oversized), None);

        assert_eq!(decode_clipboard_frame(b"not-json"), None);
        assert_eq!(decode_clipboard_frame(b""), None);
        assert_eq!(decode_clipboard_frame(b"123"), None);
        assert_eq!(decode_clipboard_frame(br#""""#), None);

        let too_long = serde_json::to_vec(&"a".repeat(MAX_CLIPBOARD_CHARS + 1)).unwrap();
        assert_eq!(decode_clipboard_frame(&too_long), None);
    }

    #[tokio::test]
    async fn read_clipboard_frame_requires_newline_and_bounds_size() {
        let valid = b"\"hello world\"\ntrailing";
        assert_eq!(read_clipboard_frame(&valid[..]).await.as_deref(), Some("hello world"));

        // EOF without newline rejected
        let no_nl = b"\"hello\"";
        assert_eq!(read_clipboard_frame(&no_nl[..]).await, None);

        // Oversized without newline rejected
        let huge = vec![b'a'; MAX_CLIPBOARD_FRAME_BYTES + 5];
        assert_eq!(read_clipboard_frame(&huge[..]).await, None);
    }

    #[tokio::test]
    async fn copy_uses_stdin_and_never_exposes_secret_in_proc_cmdline() {
        // Test invariants #71 & #72
        let dir = tempfile::tempdir().unwrap();
        let fake_copy = dir.path().join("wl-copy");
        let capture = dir.path().join("capture");
        let cmdline_capture = dir.path().join("cmdline");

        // Fake wl-copy records its own /proc/$$/cmdline AND captures stdin.
        let script = "#!/bin/sh\ncat /proc/$$/cmdline > \"$INFOMARCHY_CMDLINE\"\ncat > \"$INFOMARCHY_CAPTURE\"\nsleep 0.15\n";
        std::fs::write(&fake_copy, script).unwrap();
        std::fs::set_permissions(&fake_copy, std::fs::Permissions::from_mode(0o700)).unwrap();

        let secret = "private prompt that must never enter argv";
        let cap_str = capture.to_string_lossy().into_owned();
        let cmd_str = cmdline_capture.to_string_lossy().into_owned();
        let res = copy_text_with_bin(
            secret,
            fake_copy.as_os_str(),
            Some(&[("INFOMARCHY_CAPTURE", &cap_str), ("INFOMARCHY_CMDLINE", &cmd_str)]),
            Duration::from_secs(5),
        )
        .await;

        assert!(res.ok, "expected ok, got: {}", res.message);
        assert_eq!(std::fs::read_to_string(&capture).unwrap(), secret);
        let raw_cmdline = std::fs::read(&cmdline_capture).unwrap();
        let cmdline_text = String::from_utf8_lossy(&raw_cmdline);
        assert!(
            !cmdline_text.contains(secret),
            "secret leaked into /proc/<pid>/cmdline: {cmdline_text:?}"
        );
    }
}
