//! `dashboard.json` load/save shared with the QML plugin. **Frozen**
//! (architect). Atomic 0600 write (temp + rename) via the same rules as
//! `InfoSettings.persist()`; load via `DashboardSettings::from_json_lenient`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use infomarchy_core::DashboardSettings;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

    /// Missing/invalid file → defaults (exactly like the QML).
    pub fn load(&self) -> DashboardSettings {
        std::fs::read_to_string(&self.path)
            .map(|t| DashboardSettings::from_json_lenient(&t))
            .unwrap_or_default()
    }

    /// Persist (pruned, pretty, trailing newline) atomically.
    pub fn save(&self, s: &DashboardSettings) -> std::io::Result<()> {
        write_atomic(&self.path, s.to_json_pretty(infomarchy_core::now_ms()).as_bytes())
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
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
}
