//! Hover window preview (`window-preview.ts`): `grim` capture of a client
//! region into a bounded in-memory stream, downsize to 160×90 + heavy blur +
//! 320×180 upscale via `image` crate (no ImageMagick shell dependency), written
//! to an exclusive `O_CREAT|O_EXCL|O_NOFOLLOW` 0600 file inside a private 0700
//! temp directory; stale directories are safely reaped with strict ownership
//! verification.

use std::ffi::OsStr;
use std::io::{Cursor, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use infomarchy_core::ActionResult;
use nix::fcntl::OFlag;
use nix::sys::signal::{self, Signal};
use nix::unistd::{Pid, getuid};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

pub const PREVIEW_PREFIX: &str = "infomarchy-preview-";
pub const PREVIEW_TTL_MS: u64 = 5 * 60 * 1000;
pub const MAX_SWEEP_REMOVALS: usize = 32;
pub const MAX_PREVIEW_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_RAW_CAPTURE_BYTES: usize = 32 * 1024 * 1024;
pub const STAGE_TIMEOUT: Duration = Duration::from_millis(4000);

const MAX_DECODE_DIMENSION: u32 = 16_384;
const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

/// A freshly created, exclusively opened preview destination.
#[derive(Debug)]
pub struct PreviewTarget {
    pub directory: PathBuf,
    pub path: PathBuf,
    pub file: std::fs::File,
}

/// Validate a Hyprland hex window address (`^0x[0-9a-f]{1,32}$`), lowercased.
pub fn valid_window_address(value: &str) -> Option<String> {
    crate::hyprland::valid_window_address(value)
}

/// Only names matching `^infomarchy-preview-[A-Za-z0-9]{6}$`.
/// A prefix-only check could delete unrelated user directories.
pub fn is_preview_dir_name(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix(PREVIEW_PREFIX) else {
        return false;
    };
    suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Filter `(name, age_ms)` pairs to expired preview directories matching our
/// exact mkdtemp name shape (`window-preview.ts` `expiredPreviewDirectories`).
pub fn expired_preview_directories(ages: &[(&str, u64)], ttl_ms: u64) -> Vec<String> {
    ages.iter()
        .filter(|(name, age)| is_preview_dir_name(name) && *age > ttl_ms)
        .map(|(name, _)| (*name).to_owned())
        .collect()
}

/// A directory is ours only if it holds nothing except `preview.png` (or is empty).
pub fn looks_like_our_preview_directory(entries: &[&str]) -> bool {
    entries.len() <= 1 && entries.iter().all(|&entry| entry == "preview.png")
}

/// Strict ownership verification before removing a preview directory:
/// exact parent directory, exact mkdtemp name shape, real directory (not a
/// symlink), owned by our UID, containing at most `preview.png`.
pub fn owned_preview_directory(path: &Path, base_dir: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    if !is_preview_dir_name(name) || path.parent() != Some(base_dir) {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return false;
    }
    if meta.uid() != getuid().as_raw() {
        return false;
    }
    let Ok(rd) = std::fs::read_dir(path) else {
        return false;
    };
    let mut names = Vec::new();
    for entry in rd {
        let Ok(e) = entry else {
            return false;
        };
        let Some(s) = e.file_name().to_str().map(str::to_owned) else {
            return false;
        };
        names.push(s);
        if names.len() > 1 {
            return false;
        }
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    looks_like_our_preview_directory(&refs)
}

/// Explicit removal of one preview artifact (accepts either `.../preview.png`
/// or the preview directory itself). Re-checks full ownership before deleting.
pub fn remove_preview_artifact(target: &Path, base_dir: &Path) -> bool {
    let dir = if target.file_name() == Some(OsStr::new("preview.png")) {
        match target.parent() {
            Some(p) => p,
            None => return false,
        }
    } else {
        target
    };
    if !owned_preview_directory(dir, base_dir) {
        return false;
    }
    std::fs::remove_dir_all(dir).is_ok()
}

fn system_time_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Bounded stale sweep of owned preview directories older than `ttl_ms`.
pub fn reap_preview_directories(
    base_dir: &Path,
    ttl_ms: u64,
    now_ms: u64,
    limit: usize,
) -> usize {
    let Ok(rd) = std::fs::read_dir(base_dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in rd.flatten() {
        if removed >= limit {
            break;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_preview_dir_name(name) {
            continue;
        }
        let path = base_dir.join(name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let mtime_ms = system_time_ms(modified);
        if now_ms.saturating_sub(mtime_ms) <= ttl_ms {
            continue;
        }
        if !owned_preview_directory(&path, base_dir) {
            continue;
        }
        if std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn random_alnum_6() -> std::io::Result<String> {
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut urandom = std::fs::File::open("/dev/urandom")?;
    let mut out = String::with_capacity(6);
    let mut buf = [0u8; 32];
    while out.len() < 6 {
        urandom.read_exact(&mut buf)?;
        for &b in &buf {
            // Rejection sampling avoids modulo bias (248 = 62 * 4).
            if b < 248 {
                out.push(ALPHABET[(b % 62) as usize] as char);
                if out.len() == 6 {
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// Create a private `0700` random directory `base_dir/infomarchy-preview-XXXXXX`
/// and exclusively open `preview.png` inside it with
/// `O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW` mode `0600`.
pub fn create_preview_target(base_dir: &Path) -> std::io::Result<PreviewTarget> {
    let mut directory = None;
    for _ in 0..64 {
        let suffix = random_alnum_6()?;
        let candidate = base_dir.join(format!("{PREVIEW_PREFIX}{suffix}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&candidate) {
            Ok(()) => {
                directory = Some(candidate);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    let directory = directory
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::AlreadyExists, "failed to allocate preview dir"))?;

    let result = (|| -> std::io::Result<PreviewTarget> {
        let dir_name = directory
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| std::io::Error::other("invalid preview dir name"))?;
        if !is_preview_dir_name(dir_name) {
            return Err(std::io::Error::other("unexpected preview directory name"));
        }
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
        let meta = std::fs::symlink_metadata(&directory)?;
        if !meta.is_dir()
            || meta.file_type().is_symlink()
            || meta.uid() != getuid().as_raw()
            || (meta.mode() & 0o777) != 0o700
        {
            return Err(std::io::Error::other("unsafe preview directory"));
        }
        let path = directory.join("preview.png");
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(OFlag::O_NOFOLLOW.bits())
            .open(&path)?;
        Ok(PreviewTarget { directory: directory.clone(), path, file })
    })();

    if result.is_err() {
        let _ = std::fs::remove_dir_all(&directory);
    }
    result
}

/// Firm child termination contract: `SIGTERM`, wait up to `grace`, escalate to
/// `SIGKILL` if still alive, wait up to `grace` to reap. No-op if already exited.
pub async fn terminate_child(child: &mut Child, grace: Duration) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let Some(raw_pid) = child.id() else {
        return;
    };
    let Ok(pid_i32) = i32::try_from(raw_pid) else {
        return;
    };
    let pid = Pid::from_raw(pid_i32);
    let _ = signal::kill(pid, Signal::SIGTERM);
    if tokio::time::timeout(grace, child.wait()).await.is_ok() {
        return;
    }
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let _ = signal::kill(pid, Signal::SIGKILL);
    let _ = tokio::time::timeout(grace, child.wait()).await;
}

/// Downsize raw captured PNG to 160×90, apply heavy Gaussian blur (σ = 10.0),
/// upscale to 320×180, and encode to PNG (matching
/// `magick png:- -resize 160x90! -blur 0x10 -scale 320x180! png:-`).
pub fn blur_preview_png(raw_png: &[u8]) -> anyhow::Result<Vec<u8>> {
    use image::imageops::FilterType;
    use image::{DynamicImage, ImageFormat, ImageReader, Limits};

    let mut reader = ImageReader::new(Cursor::new(raw_png)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    let img = reader.decode()?;
    let small = img.resize_exact(160, 90, FilterType::Triangle).to_rgba8();
    let blurred = image::imageops::blur(&small, 10.0);
    let scaled = DynamicImage::ImageRgba8(blurred).resize_exact(320, 180, FilterType::Triangle);

    let mut out = Cursor::new(Vec::with_capacity(64 * 1024));
    scaled.write_to(&mut out, ImageFormat::Png)?;
    let bytes = out.into_inner();
    if bytes.is_empty() || bytes.len() > MAX_PREVIEW_BYTES {
        anyhow::bail!("blurred preview PNG size out of bounds ({} bytes)", bytes.len());
    }
    Ok(bytes)
}

async fn run_bounded_capture(
    bin: &OsStr,
    args: &[&str],
    extra_env: Option<&[(&str, &str)]>,
    max_bytes: usize,
    timeout: Duration,
) -> anyhow::Result<Vec<u8>> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(vars) = extra_env {
        for (k, v) in vars {
            cmd.env(k, v);
        }
    }
    let mut child = cmd.spawn()?;
    let mut stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("stdout unavailable"))?;

    let read_fut = async {
        let mut buf = Vec::new();
        let mut limited = (&mut stdout).take((max_bytes + 1) as u64);
        limited.read_to_end(&mut buf).await?;
        if buf.len() > max_bytes {
            anyhow::bail!("preview output limit exceeded ({max_bytes} bytes)");
        }
        let status = child.wait().await?;
        if !status.success() {
            anyhow::bail!("process exited with {status}");
        }
        Ok(buf)
    };

    match tokio::time::timeout(timeout, read_fut).await {
        Ok(res) => res,
        Err(_) => {
            terminate_child(&mut child, Duration::from_millis(250)).await;
            anyhow::bail!("stage timed out after {} ms", timeout.as_millis());
        }
    }
}

/// Default private base directory for preview artifacts (`$XDG_RUNTIME_DIR`,
/// falling back to `/tmp`).
pub fn default_preview_base() -> PathBuf {
    infomarchy_core::paths::runtime_dir()
}

/// Capture and blur the Hyprland window at `address`, returning the absolute
/// path to the private 0600 PNG in `ActionResult::data`.
pub async fn capture(address: &str) -> ActionResult {
    capture_with_bins(
        address,
        &default_preview_base(),
        OsStr::new("hyprctl"),
        OsStr::new("grim"),
        None,
    )
    .await
}

/// Testable preview capture pipeline with explicit base directory and binaries.
pub async fn capture_with_bins(
    address: &str,
    base_dir: &Path,
    hyprctl_bin: &OsStr,
    grim_bin: &OsStr,
    extra_env: Option<&[(&str, &str)]>,
) -> ActionResult {
    let Some(addr) = valid_window_address(address) else {
        return ActionResult::err("invalid window address");
    };

    let clients_raw = match run_bounded_capture(
        hyprctl_bin,
        &["clients", "-j"],
        extra_env,
        MAX_PREVIEW_BYTES,
        STAGE_TIMEOUT,
    )
    .await
    {
        Ok(b) => b,
        Err(e) => return ActionResult::err(format!("hyprctl clients failed: {e}")),
    };

    let clients: Vec<crate::hyprland::HyprClient> = match serde_json::from_slice(&clients_raw) {
        Ok(c) => c,
        Err(e) => return ActionResult::err(format!("hyprctl clients invalid JSON: {e}")),
    };

    let Some(client) = clients.iter().find(|c| c.address.eq_ignore_ascii_case(&addr)) else {
        return ActionResult::err("window client not found");
    };
    let [x, y] = client.at;
    let [w, h] = client.size;
    if w < 20 || h < 20 {
        return ActionResult::err("window too small for preview");
    }

    let now_ms = system_time_ms(SystemTime::now());
    reap_preview_directories(base_dir, PREVIEW_TTL_MS, now_ms, MAX_SWEEP_REMOVALS);

    let geometry = format!("{x},{y} {w}x{h}");
    // Strict argv: `["grim", "-g", geometry, "-"]` — streams PNG to stdout,
    // never touches any predictable path on disk.
    let raw_png = match run_bounded_capture(
        grim_bin,
        &["-g", &geometry, "-"],
        extra_env,
        MAX_RAW_CAPTURE_BYTES,
        STAGE_TIMEOUT,
    )
    .await
    {
        Ok(b) if !b.is_empty() => b,
        Ok(_) => return ActionResult::err("grim produced empty output"),
        Err(e) => return ActionResult::err(format!("grim failed: {e}")),
    };

    let blurred = match tokio::task::spawn_blocking(move || blur_preview_png(&raw_png)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(e)) => return ActionResult::err(format!("preview blur failed: {e}")),
        Err(e) => return ActionResult::err(format!("preview blur task failed: {e}")),
    };

    let mut target = match create_preview_target(base_dir) {
        Ok(t) => t,
        Err(e) => return ActionResult::err(format!("preview temp target failed: {e}")),
    };

    let write_ok = target.file.write_all(&blurred).and_then(|_| target.file.sync_all());
    drop(target.file);
    if let Err(e) = write_ok {
        let _ = std::fs::remove_dir_all(&target.directory);
        return ActionResult::err(format!("preview write failed: {e}"));
    }

    let path_str = target.path.to_string_lossy().into_owned();
    ActionResult {
        ok: true,
        message: "captured window preview".into(),
        navigated: false,
        data: Some(serde_json::json!({ "path": path_str, "address": addr })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn valid_window_address_invariants() {
        // Test invariant #40
        assert_eq!(valid_window_address("0xAbC123").as_deref(), Some("0xabc123"));
        assert_eq!(valid_window_address("title:anything"), None);
        assert_eq!(valid_window_address("0x123; grim /tmp/leak"), None);
        assert_eq!(valid_window_address(""), None);
    }

    #[test]
    fn create_preview_target_is_exclusive_private_and_no_follow() {
        // Test invariant #41
        let base = tempfile::tempdir().unwrap();
        let target = create_preview_target(base.path()).unwrap();
        assert!(target.directory.starts_with(base.path()));
        let dir_name = target.directory.file_name().unwrap().to_str().unwrap();
        assert!(is_preview_dir_name(dir_name));

        let dmeta = std::fs::symlink_metadata(&target.directory).unwrap();
        assert_eq!(dmeta.mode() & 0o777, 0o700);

        let fmeta = std::fs::symlink_metadata(&target.path).unwrap();
        assert!(!fmeta.file_type().is_symlink());
        assert_eq!(fmeta.mode() & 0o777, 0o600);

        // Second O_CREAT | O_EXCL | O_NOFOLLOW open MUST fail.
        let second = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(OFlag::O_NOFOLLOW.bits())
            .open(&target.path);
        assert!(second.is_err());
        drop(target.file);
    }

    #[test]
    fn legacy_predictable_symlink_victim_remains_untouched() {
        // Test invariant #42 & #43
        let base = tempfile::tempdir().unwrap();
        let victim = base.path().join("victim");
        let legacy = base.path().join(format!("infomarchy-preview-{}.png", std::process::id()));
        std::fs::write(&victim, "unchanged").unwrap();
        symlink(&victim, &legacy).unwrap();

        let mut target = create_preview_target(base.path()).unwrap();
        target.file.write_all(b"preview").unwrap();
        drop(target.file);

        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "unchanged");
        assert_ne!(target.path, legacy);
    }

    #[tokio::test]
    async fn capture_e2e_streams_grim_blurs_and_writes_0600() {
        // Test invariant #44 (Rust port using in-process `image` blur instead of `magick`)
        let base = tempfile::tempdir().unwrap();
        let fake_bin = base.path().join("bin");
        std::fs::create_dir(&fake_bin).unwrap();

        // Generate a real tiny PNG to feed out of fake `grim`.
        let sample_png = base.path().join("sample.png");
        image::RgbaImage::from_pixel(100, 80, image::Rgba([20, 140, 220, 255]))
            .save(&sample_png)
            .unwrap();

        let grim_args_file = base.path().join("grim-args");
        let hyprctl = fake_bin.join("hyprctl");
        let grim = fake_bin.join("grim");
        std::fs::write(
            &hyprctl,
            "#!/bin/sh\nprintf '%s' '[{\"address\":\"0xabc\",\"at\":[10,20],\"size\":[100,80]}]'\n",
        )
        .unwrap();
        std::fs::write(
            &grim,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncat '{}'\n",
                grim_args_file.display(),
                sample_png.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hyprctl, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&grim, std::fs::Permissions::from_mode(0o700)).unwrap();

        let res = capture_with_bins(
            "0xAbC",
            base.path(),
            hyprctl.as_os_str(),
            grim.as_os_str(),
            None,
        )
        .await;
        assert!(res.ok, "capture failed: {}", res.message);
        let out_path = PathBuf::from(res.data.unwrap()["path"].as_str().unwrap());
        assert!(out_path.starts_with(base.path()));
        assert!(is_preview_dir_name(
            out_path.parent().unwrap().file_name().unwrap().to_str().unwrap()
        ));
        assert_eq!(std::fs::symlink_metadata(&out_path).unwrap().mode() & 0o777, 0o600);

        // Verify blurred PNG dimensions are 320x180
        let decoded = image::open(&out_path).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (320, 180));

        // Verify grim argv is exact `["-g", "10,20 100x80", "-"]` with no output file path
        let args: Vec<String> = std::fs::read_to_string(&grim_args_file)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(args, vec!["-g", "10,20 100x80", "-"]);
    }

    #[test]
    fn expired_and_ownership_checks() {
        // Test invariants #45 & #46
        let ages = [
            ("infomarchy-preview-Ab3xYz", 10 * 60_000),
            ("infomarchy-preview-Qw9rTu", 1_000),
            ("infomarchy-preview-not-created-by-this-plugin", 10 * 60_000),
            ("unrelated-old", 10 * 60_000),
        ];
        assert_eq!(
            expired_preview_directories(&ages, 5 * 60_000),
            vec!["infomarchy-preview-Ab3xYz"]
        );

        assert!(looks_like_our_preview_directory(&[]));
        assert!(looks_like_our_preview_directory(&["preview.png"]));
        assert!(!looks_like_our_preview_directory(&["preview.png", "notes.txt"]));
        assert!(!looks_like_our_preview_directory(&["important.db"]));
    }

    #[test]
    fn reap_skips_foreign_and_fresh_dirs_and_respects_limit() {
        // Test invariants #47, #48, #50
        let base = tempfile::tempdir().unwrap();
        let foreign = base.path().join("infomarchy-preview-Zz9Yy8");
        std::fs::create_dir(&foreign).unwrap();
        std::fs::write(foreign.join("keep-me"), "user data").unwrap();

        let future_ms = system_time_ms(SystemTime::now()) + 10_000;
        assert_eq!(reap_preview_directories(base.path(), 0, future_ms, 32), 0);
        assert!(foreign.join("keep-me").is_file());

        // Fresh target + bystander
        let target = create_preview_target(base.path()).unwrap();
        drop(target.file);
        let bystander = base.path().join("someone-elses-dir");
        std::fs::create_dir(&bystander).unwrap();

        let now_ms = system_time_ms(SystemTime::now());
        assert_eq!(reap_preview_directories(base.path(), PREVIEW_TTL_MS, now_ms, 32), 0);
        assert!(target.directory.is_dir());

        assert_eq!(reap_preview_directories(base.path(), 0, now_ms + 10_000, 32), 1);
        assert!(!target.directory.exists());
        assert!(bystander.is_dir());
        assert!(foreign.join("keep-me").is_file());

        // Capped sweep: 5 targets, limit 2 then limit 10
        for _ in 0..5 {
            let t = create_preview_target(base.path()).unwrap();
            drop(t.file);
        }
        let sweep_now = system_time_ms(SystemTime::now()) + 10_000;
        assert_eq!(reap_preview_directories(base.path(), 0, sweep_now, 2), 2);
        assert_eq!(reap_preview_directories(base.path(), 0, sweep_now, 10), 3);
    }

    #[test]
    fn remove_preview_artifact_removes_only_owned_targets() {
        // Test invariant #49
        let base = tempfile::tempdir().unwrap();
        let a = create_preview_target(base.path()).unwrap();
        drop(a.file);
        let b = create_preview_target(base.path()).unwrap();
        drop(b.file);

        assert!(owned_preview_directory(&a.directory, base.path()));
        assert!(remove_preview_artifact(&a.path, base.path()));
        assert!(!a.directory.exists());
        assert!(b.directory.is_dir());
        assert!(remove_preview_artifact(&b.directory, base.path()));
        assert!(!b.directory.exists());

        let foreign = base.path().join("infomarchy-preview-Ab12Cd");
        std::fs::create_dir(&foreign).unwrap();
        std::fs::write(foreign.join("user.txt"), "x").unwrap();
        assert!(!remove_preview_artifact(&foreign, base.path()));
        assert!(!remove_preview_artifact(&base.path().join("not-ours"), base.path()));
        assert!(!remove_preview_artifact(&a.directory, Path::new("/elsewhere")));
        assert!(foreign.join("user.txt").is_file());
    }

    #[tokio::test]
    async fn terminate_escalates_term_to_kill_and_reaps() {
        // Test invariant #51
        let mut child = Command::new("/bin/sh")
            .args(["-c", "trap '' TERM; while true; do sleep 1; done"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Allow child shell to install SIGTERM trap.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let started = std::time::Instant::now();
        terminate_child(&mut child, Duration::from_millis(200)).await;
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(2), "took too long: {elapsed:?}");
        let status = child.try_wait().unwrap().expect("child should be reaped");
        assert_eq!(status.signal(), Some(9), "expected SIGKILL, got {status:?}");
    }
}
