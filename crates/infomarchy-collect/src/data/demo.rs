//! Demo mode (`demoSnapshot()`): deterministic, sanitized sample data touching
//! no `/proc`, no filesystem, no network, and writing no state files.

use std::collections::BTreeMap;

use chrono::{DateTime, Local, SecondsFormat, TimeZone, Timelike, Utc};
use indexmap::IndexMap;
use infomarchy_core::heatmap::{ActivityHeatmap, ForgeCell, ForgeHeatmap, HeatCell, WeekCount, HEATMAP_CELLS};
use infomarchy_core::machine::{
    CpuDetail, CpuStats, DiskStats, GpuProc, GpuRow, GpuSummary, MachineStats, MemStats, NetStats, PingStats,
    ProcRow, ProcsStats,
};
use infomarchy_core::providers::{
    GrokBotState, LoadedModel, LocalAiState, OllamaModel, ProviderCount, ProviderHistory, ProvidersState,
};
use infomarchy_core::recent::RecentTask;
use infomarchy_core::session::{
    AiSession, CiState, GitState, HostKind, RepoChanges, SessionHost, SessionResources, WindowRef,
};
use infomarchy_core::snapshot::{AiState, Snapshot};
use infomarchy_core::swarm::SwarmBoardState;
use infomarchy_core::usage::{ProviderUsage, UsageLimit, UsageLimits};

use crate::data::heatmap::{activity_cell_index, day_starts, local_day_key};
use crate::data::repo_health::{limit_forecast, project_health, workspace_groups};

fn iso_utc(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// Deterministic, sanitized demo snapshot at `stamp` (epoch ms).
/// Touches no `/proc`, no files, and no network.
pub fn demo_snapshot(stamp: i64) -> Snapshot {
    let days = day_starts(stamp, 7);
    let usage_days: Vec<String> = days.iter().map(|d| local_day_key(*d)).collect();
    let now_hour = Local
        .timestamp_millis_opt(stamp)
        .single()
        .map(|d| d.hour() as usize)
        .unwrap_or(12);

    // 168-cell deterministic Activity heatmap
    let mut cells = Vec::with_capacity(HEATMAP_CELLS);
    for index in 0..HEATMAP_CELLS {
        let hour = index % 24;
        let day = index / 24;
        let n: u32 = if (hour + day * 3) % 11 == 0 {
            7
        } else if (hour + day) % 5 == 0 {
            3
        } else if hour > 8 && hour < 19 {
            1
        } else {
            0
        };
        let mut by_provider = BTreeMap::new();
        if n > 0 {
            let prov = match index % 3 {
                0 => "claude",
                1 => "codex",
                _ => "opencode",
            };
            by_provider.insert(prov.to_owned(), n);
        }
        cells.push(HeatCell { total: n, by_provider });
    }

    // 168-cell deterministic GitHub heatmap + Gitea variant (commit -> push)
    let mut gh_cells = Vec::with_capacity(HEATMAP_CELLS);
    let mut gh_counts: BTreeMap<String, WeekCount> = BTreeMap::new();
    for index in 0..HEATMAP_CELLS {
        let hour = index % 24;
        let day = index / 24;
        if !(7..=22).contains(&hour) {
            gh_cells.push(ForgeCell::default());
            continue;
        }
        let commits: u32 = if (hour + day * 5) % 4 == 0 {
            4 + ((hour * 7 + day) % 5) as u32
        } else if (hour + day) % 3 == 0 {
            1
        } else {
            0
        };
        let mut by_kind = BTreeMap::new();
        if commits > 0 {
            by_kind.insert("commit".to_owned(), commits);
        }
        if (hour + day * 2) % 9 == 0 {
            by_kind.insert("pr".to_owned(), 1);
        }
        if (hour * 3 + day) % 11 == 0 {
            by_kind.insert("review".to_owned(), 2);
        }
        if (hour + day * 7) % 13 == 0 {
            by_kind.insert("issue".to_owned(), 1);
        }
        if (hour * 5 + day) % 10 == 0 {
            by_kind.insert("comment".to_owned(), 1);
        }
        let total: u32 = by_kind.values().sum();
        let mut by_repo = BTreeMap::new();
        if total > 0 {
            let repo = match index % 3 {
                0 => "demo/atlas",
                1 => "demo/orbit",
                _ => "demo/beacon",
            };
            by_repo.insert(repo.to_owned(), total);
        }
        for (kind, &n) in &by_kind {
            let entry = gh_counts
                .entry(kind.clone())
                .or_insert_with(|| WeekCount { week: 0, today: Some(0) });
            entry.week += n;
            if day == 6 && hour <= now_hour {
                *entry.today.get_or_insert(0) += n;
            }
        }
        gh_cells.push(ForgeCell { total, by_kind, by_repo });
    }

    let github = ForgeHeatmap {
        state: "ok".into(),
        login: "demo".into(),
        fetched_at: stamp - 90_000,
        coverage: "complete".into(),
        covered_from: days[0],
        error: String::new(),
        days: days.clone(),
        cells: gh_cells.clone(),
        counts: gh_counts.clone(),
    };

    let gitea_cells: Vec<ForgeCell> = gh_cells
        .into_iter()
        .map(|mut cell| {
            if let Some(c) = cell.by_kind.remove("commit") {
                cell.by_kind.insert("push".to_owned(), c);
            }
            cell
        })
        .collect();
    let gitea_counts: BTreeMap<String, WeekCount> = gh_counts
        .into_iter()
        .map(|(k, v)| (if k == "commit" { "push".to_owned() } else { k }, v))
        .collect();
    let gitea = ForgeHeatmap {
        state: "ok".into(),
        login: "demo".into(),
        fetched_at: stamp - 90_000,
        coverage: "complete".into(),
        covered_from: days[0],
        error: String::new(),
        days: days.clone(),
        cells: gitea_cells,
        counts: gitea_counts,
    };

    // 3 sanitized live sessions
    let sessions = vec![
        AiSession {
            provider: "codex".into(),
            pid: 42421,
            cwd: "~/Code/atlas".into(),
            project: "atlas".into(),
            started_at: stamp - 38 * 60_000,
            uptime_sec: (38 * 60) as f64,
            session: "demo-codex-session".into(),
            session_ids: vec!["demo-codex-session".into()],
            busy: true,
            topic: "Hardening atomic state persistence".into(),
            topic_at: stamp - 90_000,
            window: Some(WindowRef {
                address: "0xd001".into(),
                title: "Implementing bounded snapshot transport".into(),
                class: "com.mitchellh.ghostty".into(),
                workspace: 2,
            }),
            resources: Some(SessionResources {
                cpu_pct: 18.4,
                rss: 912_261_120,
                processes: 7,
                gpu_memory: None,
            }),
            repo_root: "~/Code/atlas".into(),
            git: Some(GitState {
                branch: "release/dashboard".into(),
                dirty: 4,
                staged: 1,
                untracked: 1,
                files: vec![
                    "collector.ts".into(),
                    "InfoView.qml".into(),
                    "tests/dashboard.test.ts".into(),
                    "README.md".into(),
                ],
                ahead: 2,
                behind: 0,
                conflicts: 0,
                upstream: String::new(),
            }),
            hosts: vec![SessionHost {
                kind: HostKind::Tmux,
                label: "tmux build:2.0".into(),
                session: Some("build".into()),
                window: Some("2".into()),
                pane: Some("0".into()),
                pane_id: Some("%4".into()),
                attached: Some(true),
                ..Default::default()
            }],
            changes: Some(RepoChanges {
                fingerprint: "atlas-demo-2".into(),
                count: 4,
                staged: 1,
                untracked: 1,
                files: vec![
                    "collector.ts".into(),
                    "InfoView.qml".into(),
                    "tests/dashboard.test.ts".into(),
                    "README.md".into(),
                ],
                test_files: 1,
                additions: 186,
                deletions: 24,
                head: "a11a5d00".into(),
                head_short: "a11a5d0".into(),
                commit_subject: "feat: add operations intelligence".into(),
                committed_at: stamp - 12 * 60_000,
            }),
            ci: Some(CiState {
                state: "in_progress".into(),
                name: "test".into(),
                head_sha: "a11a5d00".into(),
                updated_at: iso_utc(stamp - 2 * 60_000),
                checked_at: stamp,
                stale: false,
            }),
            ..Default::default()
        },
        AiSession {
            provider: "claude".into(),
            pid: 42463,
            cwd: "~/Code/orbit".into(),
            project: "orbit".into(),
            started_at: stamp - 74 * 60_000,
            uptime_sec: (74 * 60) as f64,
            session: "demo-claude-session".into(),
            session_ids: vec!["demo-claude-session".into()],
            busy: false,
            topic: "Reviewing plugin submission checks".into(),
            topic_at: stamp - 4 * 60_000,
            window: Some(WindowRef {
                address: "0xd002".into(),
                title: "Waiting for marketplace review".into(),
                class: "kitty".into(),
                workspace: 4,
            }),
            resources: Some(SessionResources {
                cpu_pct: 2.1,
                rss: 604_241_920,
                processes: 5,
                gpu_memory: None,
            }),
            repo_root: "~/Code/orbit".into(),
            git: Some(GitState { branch: "main".into(), ..Default::default() }),
            attention: "waiting".into(),
            attention_reason: "waiting for your permission".into(),
            attention_action: "answer".into(),
            attention_detail: "Waiting for marketplace review approval".into(),
            hosts: vec![SessionHost {
                kind: HostKind::Boomux,
                label: "Boomux release / reviewer".into(),
                workspace: Some("release".into()),
                shell: Some("reviewer".into()),
                shell_id: Some("demo-boomux-shell".into()),
                run_id: Some("demo-boomux-run".into()),
                ..Default::default()
            }],
            changes: Some(RepoChanges {
                fingerprint: "orbit-demo-1".into(),
                head: "0b17cafe".into(),
                head_short: "0b17caf".into(),
                commit_subject: "security: pass marketplace review".into(),
                committed_at: stamp - 48 * 60_000,
                ..Default::default()
            }),
            ci: Some(CiState {
                state: "success".into(),
                name: "validate".into(),
                head_sha: "0b17cafe".into(),
                updated_at: iso_utc(stamp - 44 * 60_000),
                checked_at: stamp,
                stale: false,
            }),
            ..Default::default()
        },
        AiSession {
            provider: "opencode".into(),
            pid: 42511,
            cwd: "~/Code/beacon".into(),
            project: "beacon".into(),
            started_at: stamp - 16 * 60_000,
            uptime_sec: (16 * 60) as f64,
            session: "demo-opencode-session".into(),
            session_ids: vec!["demo-opencode-session".into()],
            busy: true,
            topic: "Building interactive model controls".into(),
            topic_at: stamp - 45_000,
            window: Some(WindowRef {
                address: "0xd003".into(),
                title: "Local AI model controls".into(),
                class: "Alacritty".into(),
                workspace: 6,
            }),
            resources: Some(SessionResources {
                cpu_pct: 9.7,
                rss: 486_539_264,
                processes: 4,
                gpu_memory: Some(1_288_490_188),
            }),
            repo_root: "~/Code/beacon".into(),
            git: Some(GitState {
                branch: "feat/local-ai".into(),
                dirty: 2,
                untracked: 1,
                files: vec!["LocalAi.qml".into(), "local-ai.test.ts".into()],
                ahead: 1,
                ..Default::default()
            }),
            hosts: vec![SessionHost {
                kind: HostKind::Herdr,
                label: "Herdr w2 / w2:t3 / w2:p7".into(),
                workspace_id: Some("w2".into()),
                tab_id: Some("w2:t3".into()),
                pane_id: Some("w2:p7".into()),
                ..Default::default()
            }],
            changes: Some(RepoChanges {
                fingerprint: "beacon-demo-3".into(),
                count: 2,
                untracked: 1,
                files: vec!["LocalAi.qml".into(), "local-ai.test.ts".into()],
                test_files: 1,
                additions: 94,
                deletions: 8,
                head: "bea00ace".into(),
                head_short: "bea00ac".into(),
                commit_subject: "feat: control local models".into(),
                committed_at: stamp - 35 * 60_000,
                ..Default::default()
            }),
            ci: Some(CiState {
                state: "failure".into(),
                name: "qml-check".into(),
                head_sha: "bea00ace".into(),
                updated_at: iso_utc(stamp - 8 * 60_000),
                checked_at: stamp,
                stale: false,
            }),
            ..Default::default()
        },
    ];

    let prompt_seeds = [
        ("codex", "atlas", "Verify atomic state writes and output limits", "demo-codex-session"),
        ("claude", "orbit", "Review the marketplace submission checklist", "demo-claude-session"),
        ("opencode", "beacon", "Add selectable local model controls", "demo-opencode-session"),
        ("codex", "atlas", "Make activity details follow the pointer", "closed-demo-session"),
        ("claude", "orbit", "Audit desktop layout at 1920 by 1080", "closed-demo-session-2"),
        ("opencode", "beacon", "Test prompt search and smooth scrolling", "closed-demo-session-3"),
        ("codex", "atlas", "Summarize each live session topic", "demo-codex-session"),
        ("claude", "orbit", "Keep every dashboard module removable", "demo-claude-session"),
        ("opencode", "beacon", "Persist the right column card order", "demo-opencode-session"),
        ("codex", "atlas", "Show cached external connectivity data", "closed-demo-session-4"),
    ];
    let recent: Vec<RecentTask> = prompt_seeds
        .iter()
        .enumerate()
        .map(|(idx, (prov, proj, text, sess))| {
            let ts = stamp - idx as i64 * 7 * 60_000;
            let win = match idx % 3 {
                0 => WindowRef { address: "0xd001".into(), workspace: 2, ..Default::default() },
                1 => WindowRef { address: "0xd002".into(), workspace: 4, ..Default::default() },
                _ => WindowRef { address: "0xd003".into(), workspace: 6, ..Default::default() },
            };
            RecentTask {
                provider: (*prov).into(),
                ts,
                project: format!("~/Code/{proj}"),
                text: (*text).into(),
                session: (*sess).into(),
                activity_cell: activity_cell_index(ts, &days),
                live: idx < 3 || matches!(idx, 6..=8),
                window: Some(win),
                ..Default::default()
            }
        })
        .collect();

    let mut counts = BTreeMap::new();
    counts.insert("claude".into(), ProviderCount { today: 18, week: 96, total: 640 });
    counts.insert("codex".into(), ProviderCount { today: 27, week: 144, total: 1102 });
    counts.insert("opencode".into(), ProviderCount { today: 11, week: 51, total: 214 });

    let providers = ProvidersState {
        claude: ProviderHistory { present: true, prompts: Some(640), ..Default::default() },
        codex: ProviderHistory { present: true, prompts: Some(1102), thread_count: Some(37), ..Default::default() },
        grok: ProviderHistory { present: true, sessions: Some(9), ..Default::default() },
        grok_bot: GrokBotState { present: true, sessions: 4, unread: 1, awaiting: 0, ..Default::default() },
        opencode: ProviderHistory { present: true, prompts: Some(214), sessions: Some(12), ..Default::default() },
        ollama: LocalAiState {
            present: true,
            up: true,
            loaded: vec![LoadedModel { name: "qwen3:8b".into(), vram: 6_442_450_944, size: None, expires_at: None }],
            models: vec![
                OllamaModel { name: "qwen3:8b".into(), size: 5_200_000_000, parameter_size: "8.2B".into(), quantization: "Q4_K_M".into() },
                OllamaModel { name: "gemma3:4b".into(), size: 3_300_000_000, parameter_size: "4.3B".into(), quantization: "Q4_K_M".into() },
            ],
            model_count: 2,
            host: None,
            error: None,
        },
        ..Default::default()
    };

    let make_limit = |label: &str, pct: f64, reset_ms: i64| {
        let resets_at = iso_utc(reset_ms);
        let forecast = limit_forecast(label, pct, &resets_at, stamp);
        UsageLimit { label: label.into(), title: label.into(), percent: pct, resets_at, forecast }
    };
    let mut usage: UsageLimits = IndexMap::new();
    usage.insert(
        "claude".into(),
        ProviderUsage {
            name: "Claude".into(),
            ready: true,
            tier_label: "Max".into(),
            has_token_data: true,
            today_prompts: 18,
            today_total_tokens: 184_000,
            limits: vec![
                make_limit("SESSION", 0.46, stamp + (2.1 * 3_600_000.0) as i64),
                make_limit("WEEKLY", 0.61, stamp + (3.4 * 86_400_000.0) as i64),
            ],
            ..Default::default()
        },
    );
    usage.insert(
        "codex".into(),
        ProviderUsage {
            name: "Codex".into(),
            ready: true,
            tier_label: "Pro".into(),
            has_token_data: true,
            today_prompts: 27,
            today_total_tokens: 311_000,
            limits: vec![
                make_limit("5-HOUR", 0.38, stamp + (3.2 * 3_600_000.0) as i64),
                make_limit("7-DAY", 0.54, stamp + (4.2 * 86_400_000.0) as i64),
            ],
            ..Default::default()
        },
    );

    let machine = MachineStats {
        cpu: CpuStats { pct: Some(27.4), load: vec![1.18, 0.92, 0.76], cores: 16 },
        mem: MemStats {
            total: 34_359_738_368,
            used: 15_246_073_856,
            pct: 44.4,
            swap_total: 8_589_934_592,
            swap_used: 0,
        },
        disks: vec![DiskStats {
            mount: "/".into(),
            size: 1_999_844_147_200,
            used: 816_043_786_240,
            avail: 1_183_800_360_960,
            pct: 40.8,
        }],
        net: NetStats {
            dev: "wlan0".into(),
            wireless: true,
            ssid: Some("Omarchy Lab".into()),
            signal: Some(-47),
            addr: Some("192.0.2.15".into()),
            rx_rate: 2_420_000.0,
            tx_rate: 386_000.0,
            ..Default::default()
        },
        ping: PingStats { host: "1.1.1.1".into(), label: "cloudflare".into(), ms: Some(18.6), ok: true },
        battery: None,
        gpu: Some(GpuSummary {
            name: "NVIDIA RTX 4070".into(),
            util: 31.0,
            mem_used: 3_006_477_312,
            mem_total: 12_884_901_888,
            temp: Some(49.0),
        }),
        gpus: vec![GpuRow {
            index: 0,
            uuid: "GPU-demo-0".into(),
            name: "NVIDIA RTX 4070".into(),
            util: 31.0,
            mem_used: 3_006_477_312,
            mem_total: 12_884_901_888,
            temp: Some(49.0),
            ..Default::default()
        }],
        temp: Some(52.0),
        uptime: Some(186_300.0),
        external_ip: Some("203.0.113.42".into()),
        procs: ProcsStats {
            total: 412,
            threads: 2381,
            list: vec![
                ProcRow { pid: 4121, ppid: 1, name: "python".into(), cmd: "python train.py --epochs 40".into(), user: "alex".into(), state: "R".into(), threads: 24, cpu: Some(312.4), mem: 4_831_838_208, mem_pct: 14.1 },
                ProcRow { pid: 1873, ppid: 1, name: "Hyprland".into(), cmd: "Hyprland".into(), user: "alex".into(), state: "S".into(), threads: 12, cpu: Some(6.2), mem: 402_653_184, mem_pct: 1.2 },
                ProcRow { pid: 2290, ppid: 1873, name: "quickshell".into(), cmd: "quickshell -c omarchy".into(), user: "alex".into(), state: "S".into(), threads: 31, cpu: Some(4.8), mem: 611_319_808, mem_pct: 1.8 },
                ProcRow { pid: 3304, ppid: 1873, name: "chromium".into(), cmd: "chromium --ozone-platform=wayland".into(), user: "alex".into(), state: "S".into(), threads: 44, cpu: Some(2.1), mem: 1_288_490_188, mem_pct: 3.7 },
            ],
        },
        gpu_procs: vec![
            GpuProc { gpu: 0, pid: 4121, kind: "C".into(), sm: Some(88.0), mem: Some(41.0), enc: None, dec: None, vram: Some(2_147_483_648), name: "python".into(), cmd: "python train.py --epochs 40".into() },
            GpuProc { gpu: 0, pid: 1873, kind: "G".into(), sm: Some(3.0), mem: Some(1.0), enc: None, dec: None, vram: Some(377_487_360), name: "Hyprland".into(), cmd: "Hyprland".into() },
            GpuProc { gpu: 0, pid: 3304, kind: "C+G".into(), sm: Some(1.0), mem: Some(0.0), enc: None, dec: Some(2.0), vram: Some(146_800_640), name: "chromium".into(), cmd: "chromium --ozone-platform=wayland".into() },
        ],
        cpu_detail: CpuDetail::default(),
    };

    let projects = project_health(&sessions);
    let workspaces = workspace_groups(&sessions);
    let attention = vec![sessions[1].clone()];

    Snapshot {
        ts: stamp,
        hypr_lua: true,
        host: Some("omarchy-demo".into()),
        user: Some("alex".into()),
        machine,
        upstairs: None,
        demo: true,
        ai: AiState {
            sessions,
            projects,
            workspaces,
            attention,
            events: Vec::new(),
            collisions: Vec::new(),
            counts,
            providers,
            usage,
            usage_days,
            heatmap: ActivityHeatmap { start: days[0], days, cells },
            github,
            gitea,
            recent,
            recent_truncated: false,
            swarms: SwarmBoardState::default(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_snapshot_is_deterministic_sanitized_and_roundtrips() {
        let now = 1_798_493_797_552;
        let s = demo_snapshot(now);
        assert!(s.demo);
        assert_eq!(s.ts, now);
        assert_eq!(s.host.as_deref(), Some("omarchy-demo"));
        assert_eq!(s.user.as_deref(), Some("alex"));
        assert_eq!(s.ai.sessions.len(), 3);
        assert_eq!(s.ai.attention.len(), 1);
        assert_eq!(s.ai.projects.len(), 3);
        assert_eq!(s.ai.workspaces.len(), 3);
        assert_eq!(s.ai.recent.len(), 10);
        assert_eq!(s.ai.heatmap.cells.len(), 168);
        assert_eq!(s.ai.github.cells.len(), 168);
        assert_eq!(s.ai.gitea.cells.len(), 168);
        assert!(s.ai.gitea.counts.contains_key("push"));
        assert!(!s.ai.gitea.counts.contains_key("commit"));
        assert_eq!(s.machine.procs.list.len(), 4);
        assert_eq!(s.machine.gpu_procs.len(), 3);
        assert_eq!(s.ai.providers.ollama.models.len(), 2);

        let back = Snapshot::from_json(&s.to_json()).unwrap();
        assert_eq!(back, s);
    }
}
