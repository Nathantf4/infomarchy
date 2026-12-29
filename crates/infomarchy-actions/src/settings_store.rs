//! `dashboard.json` load/save shared with the QML plugin. **Frozen**
//! (architect). Atomic 0600 write (temp + rename) via the same rules as
//! `InfoSettings.persist()`; load via `DashboardSettings::from_json_lenient`
//! using `O_NOFOLLOW | O_NONBLOCK` and bounded read.

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use infomarchy_core::DashboardSettings;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Hard cap on `dashboard.json` size read from disk.
const MAX_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct SettingsStore {
    pub path: PathBuf,
}

impl Default for SettingsStore {
    fn default() -> Self {
        Self { path: infomarchy_core::paths::dashboard_json() }
    }
}

impl SettingsStore {
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Missing/invalid/symlink/oversized file → defaults (never panics or blocks).
    pub fn load(&self) -> DashboardSettings {
        read_regular_bounded(&self.path, MAX_SETTINGS_BYTES)
            .map(|t| DashboardSettings::from_json_lenient(&t))
            .unwrap_or_default()
    }

    /// Persist (pruned, pretty, trailing newline) atomically.
    pub fn save(&self, s: &DashboardSettings) -> std::io::Result<()> {
        write_atomic(&self.path, s.to_json_pretty(infomarchy_core::now_ms()).as_bytes())
    }
}

fn read_regular_bounded(path: &Path, limit: u64) -> Option<String> {
    let flags = nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits();
    let f = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut buf = Vec::with_capacity(meta.len().min(64 * 1024) as usize);
    f.take(limit.saturating_add(1)).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > limit {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    if !dir.exists() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("dashboard.json");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_defaults() {
        let d = tempfile::tempdir().unwrap();
        let store = SettingsStore::at(d.path().join("infomarchy/dashboard.json"));
        assert_eq!(store.load(), DashboardSettings::default());
        let mut s = DashboardSettings::default();
        s.sections.insert("media".into(), false);
        s.privacy_mode = true;
        store.save(&s).unwrap();
        assert_eq!(store.load(), s);
        assert!(std::fs::read_to_string(&store.path).unwrap().ends_with("}\n"));
    }

    #[test]
    fn refuses_symlink_on_load() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real.json");
        let link = d.path().join("dashboard.json");
        std::fs::write(&real, r#"{"privacyMode":true}"#).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let loaded = SettingsStore::at(&link).load();
        assert!(!loaded.privacy_mode, "symlink must not be followed");
    }
}
