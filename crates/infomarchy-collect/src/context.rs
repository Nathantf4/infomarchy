//! Per-tick collection context. **Frozen interface** (architect).

use std::path::PathBuf;
use std::sync::Arc;

use infomarchy_core::{paths, DashboardSettings, EpochMs};

use crate::proc_table::ProcTable;

/// Environment switches honoured by the TS collector (tests set these).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectEnv {
    /// `INFOMARCHY_SKIP_GITHUB=1`
    pub skip_github: bool,
    /// `INFOMARCHY_SKIP_GITEA=1`
    pub skip_gitea: bool,
    /// `INFOMARCHY_SKIP_EXTERNAL_IP=1`
    pub skip_external_ip: bool,
    /// `INFOMARCHY_GITEA_LOGIN`
    pub gitea_login: Option<String>,
    /// `GITEA_HOST`
    pub gitea_host: Option<String>,
    /// `INFOMARCHY_SKIP_TOPIC_REFINE=1` (operator switch for Ollama topic refinement)
    pub skip_topic_refine: bool,
}

impl CollectEnv {
    pub fn from_process_env() -> Self {
        let flag = |k: &str| std::env::var(k).is_ok_and(|v| v == "1");
        let opt = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Self {
            skip_github: flag("INFOMARCHY_SKIP_GITHUB"),
            skip_gitea: flag("INFOMARCHY_SKIP_GITEA"),
            skip_external_ip: flag("INFOMARCHY_SKIP_EXTERNAL_IP"),
            gitea_login: opt("INFOMARCHY_GITEA_LOGIN"),
            gitea_host: opt("GITEA_HOST"),
            skip_topic_refine: flag("INFOMARCHY_SKIP_TOPIC_REFINE"),
        }
    }
}

/// Everything a collector needs for one tick. Cheap to clone.
#[derive(Debug, Clone)]
pub struct CollectContext {
    /// Tick time (epoch ms) — use this, never `now_ms()`, so a tick is consistent.
    pub now: EpochMs,
    pub home: PathBuf,
    /// `${XDG_STATE_HOME:-~/.local/state}/infomarchy`.
    pub state_dir: PathBuf,
    /// agy data dir (`~/.gemini/antigravity-cli`).
    pub agy_dir: PathBuf,
    /// Instance id for `prev-<id>.json` (Rust daemon: `rs`).
    pub instance: String,
    /// Settings snapshot (ollama host, quiet minutes, notification prefs...).
    pub settings: Arc<DashboardSettings>,
    pub env: CollectEnv,
    /// One /proc scan shared by all collectors this tick.
    pub procs: Arc<ProcTable>,
    /// Hyprland >= 0.56 (Lua dispatch).
    pub hypr_lua: bool,
}

impl CollectContext {
    /// Context rooted at the real user dirs.
    pub fn for_user(now: EpochMs, settings: Arc<DashboardSettings>, procs: Arc<ProcTable>) -> Self {
        Self {
            now,
            home: paths::home_dir(),
            state_dir: paths::state_dir(),
            agy_dir: paths::agy_dir(),
            instance: "rs".into(),
            settings,
            env: CollectEnv::from_process_env(),
            procs,
            hypr_lua: true,
        }
    }

    /// Context rooted at a temp HOME (tests / fixtures).
    pub fn for_home(home: PathBuf, now: EpochMs) -> Self {
        Self {
            now,
            state_dir: home.join(".local/state/infomarchy"),
            agy_dir: home.join(".gemini/antigravity-cli"),
            home,
            instance: "test".into(),
            settings: Arc::new(DashboardSettings::default()),
            env: CollectEnv { skip_github: true, skip_gitea: true, skip_external_ip: true, ..Default::default() },
            procs: Arc::new(ProcTable::default()),
            hypr_lua: true,
        }
    }

    /// `~/...` form of an absolute path under `home`.
    pub fn tilde(&self, path: &str) -> String {
        infomarchy_core::redact::home_relative(path, &self.home.to_string_lossy())
    }
}
