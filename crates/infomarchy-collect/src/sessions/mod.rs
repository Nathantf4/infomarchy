//! # Group A — live sessions (`collect-sessions` worker owns `sessions/**`
//! and the body of `ProcTable::scan`).
//!
//! Ports collector.ts: `scanProcs`, `providerOf`, `liveSessions`,
//! multiplexer discovery (tmux / herdr / boomux / claude background daemon),
//! Hyprland window mapping, per-tree resource attribution, session-id
//! inference, transcript-tail attention/busy parsing, staleness & zombies,
//! topic synopsis (+ optional Ollama refinement).
//!
//! Entry point used by the engine: [`collect_sessions`]. Post-processing
//! steps that need history data are separate fns the engine calls in order.

pub mod multiplexers;
pub mod procfs;
pub mod providers;
pub mod resources;
pub mod staleness;
pub mod topics;
pub mod transcripts;
pub mod windows;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use infomarchy_core::redact::ui_string;
use infomarchy_core::session::HostKind;
use infomarchy_core::{AiSession, RecentTask, SessionHost};

use crate::context::CollectContext;
use crate::sessions::multiplexers::{
    BoomuxClient, HerdrClient, TmuxState, boomux_window_for, collect_boomux_clients,
    collect_herdr_clients, fetch_tmux_inventory, herdr_window_for, is_headless, resolve_tmux_state,
    session_hosts_from_environment, tmux_pane_for_ancestors, tmux_socket_from_environment,
};
use crate::sessions::procfs::{
    MAX_FILE_BYTES, agent_whitelisted_environ, ancestors, read_history_tail,
};
use crate::sessions::providers::{
    ClaudeAgent, attach_grok_bot_roster, background_daemon_kind, claude_agents, clean_session_id,
    command_model, cursor_is_worker, load_hermes_sessions, process_session_ids, provider_of,
    read_grok_bot_roster, session_presentation,
};
use crate::sessions::resources::{gpu_memory_by_pid, sample_tree_with_gpu};
use crate::sessions::staleness::{
    AttentionSignal, attention_signal, cmd_is_turn_inhibitor, session_busy_state, title_looks_busy,
};
use crate::sessions::transcripts::{cursor_current_chat, cursor_transcript_busy};
use crate::sessions::windows::{HyprClient, client_for_pid, fetch_hypr_clients};

/// Persistent Group A state carried across ticks (topic summaries cache,
/// session-model memory, previous CPU ticks per agent tree).
#[derive(Debug, Default)]
pub struct SessionsState {
    pub resources: resources::ResourceState,
    pub topics: topics::TopicCache,
    /// session id → last known model (`prev.sessionModels`).
    pub session_models: HashMap<String, String>,
}

struct SessionDraft {
    session: AiSession,
    registry_busy: Option<bool>,
    registry_blocked: bool,
    transcript_busy: Option<bool>,
}

/// Build the live session list (newest `startedAt` first), with hosts,
/// window, resources, attention/busy, and Grok Bot roster expansion.
/// Sorting/ordering matches `liveSessions()`.
pub async fn collect_sessions(ctx: &CollectContext, state: &mut SessionsState) -> Vec<AiSession> {
    if ctx.procs.procs.is_empty() {
        return Vec::new();
    }
    let candidates = find_root_agent_pids(&ctx.procs);
    if candidates.is_empty() {
        return Vec::new();
    }

    let has_claude = candidates.iter().any(|&(_, prov)| prov == "claude");
    let has_hermes = candidates.iter().any(|&(_, prov)| prov == "hermes");
    let proc_root = Path::new("/proc");

    let (hypr_clients, gpu_by_pid, raw_tmux, claude_registry) = tokio::join!(
        fetch_hypr_clients(),
        gpu_memory_by_pid(),
        fetch_tmux_inventory(&ctx.procs, proc_root),
        async {
            if has_claude {
                claude_agents().await
            } else {
                HashMap::new()
            }
        }
    );

    let tmux = resolve_tmux_state(raw_tmux, &hypr_clients, &ctx.procs, proc_root);
    let herdr_clients = collect_herdr_clients(&ctx.procs, &hypr_clients, proc_root);
    let boomux_clients = collect_boomux_clients(&ctx.procs, &hypr_clients, proc_root);
    let hermes_by_pid = if has_hermes {
        load_hermes_sessions(&ctx.home)
    } else {
        HashMap::new()
    };

    assemble_sessions(
        ctx,
        state,
        &candidates,
        &hypr_clients,
        &gpu_by_pid,
        &tmux,
        &herdr_clients,
        &boomux_clients,
        &claude_registry,
        &hermes_by_pid,
        proc_root,
    )
}

fn find_root_agent_pids(procs: &crate::ProcTable) -> Vec<(i32, &'static str)> {
    let mut out = Vec::new();
    for pid in procs.pids() {
        let Some(p) = procs.get(pid) else { continue };
        let Some(prov) = provider_of(&p.cmd) else { continue };
        // Child suppression: skip subagents/helpers descended from another agent process.
        let mut is_child = false;
        let mut cur_ppid = p.ppid;
        let mut seen = HashSet::new();
        while cur_ppid > 1 && seen.insert(cur_ppid) {
            let Some(anc) = procs.get(cur_ppid) else { break };
            if provider_of(&anc.cmd).is_some() {
                is_child = true;
                break;
            }
            cur_ppid = anc.ppid;
        }
        if !is_child {
            out.push((pid, prov));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_sessions(
    ctx: &CollectContext,
    state: &mut SessionsState,
    candidates: &[(i32, &'static str)],
    hypr_clients: &[HyprClient],
    gpu_by_pid: &HashMap<i32, u64>,
    tmux: &TmuxState,
    herdr_clients: &[HerdrClient],
    boomux_clients: &[BoomuxClient],
    claude_registry: &HashMap<i32, ClaudeAgent>,
    hermes_by_pid: &HashMap<i32, String>,
    proc_root: &Path,
) -> Vec<AiSession> {
    let mut drafts: Vec<SessionDraft> = Vec::with_capacity(candidates.len());
    let mut next_raw_ticks: HashMap<String, u64> = HashMap::new();

    for &(pid, prov) in candidates {
        let Some(p) = ctx.procs.get(pid) else { continue };
        let headless = is_headless(prov, &p.cmd);

        // STRICT SECURITY INVARIANT: never read /proc/<pid>/environ for headless agents.
        let env = if headless {
            Vec::new()
        } else {
            agent_whitelisted_environ(pid, proc_root)
        };

        let mut win = client_for_pid(pid, hypr_clients, &ctx.procs, prov, proc_root).cloned();
        let mut hosts = session_hosts_from_environment(&env);
        let ancs = ancestors(pid, &ctx.procs);

        let mut background_kind = String::new();
        for &anc_pid in ancs.iter().skip(1) {
            if let Some(anc) = ctx.procs.get(anc_pid) {
                let kind = background_daemon_kind(&anc.cmd);
                if !kind.is_empty() {
                    background_kind = kind.to_owned();
                    hosts.push(SessionHost {
                        kind: HostKind::Background,
                        label: format!("background · {kind} daemon"),
                        ..Default::default()
                    });
                    break;
                }
            }
        }

        // tmux resolution
        let tmux_pane_hint = hosts
            .iter()
            .find(|h| h.kind == HostKind::Tmux)
            .and_then(|h| h.pane_id.as_deref())
            .unwrap_or("")
            .to_owned();
        let tmux_socket = tmux_socket_from_environment(&env);
        if let Some(pane) = tmux_pane_for_ancestors(&ancs, &tmux.panes, &tmux_pane_hint, &tmux_socket)
        {
            let pane_key = format!("{}\0pane\0{}", pane.server, pane.pane_id);
            let sess_key = format!("{}\0{}", pane.server, pane.session);
            let attached_window = tmux
                .windows
                .get(&pane_key)
                .or_else(|| tmux.windows.get(&sess_key))
                .cloned();
            if !hosts.iter().any(|h| h.kind == HostKind::Tmux) {
                hosts.push(SessionHost {
                    kind: HostKind::Tmux,
                    label: "tmux".to_owned(),
                    ..Default::default()
                });
            }
            if let Some(host) = hosts.iter_mut().find(|h| h.kind == HostKind::Tmux) {
                host.session = Some(pane.session.clone());
                host.window = Some(pane.window.clone());
                host.pane = Some(pane.pane.clone());
                host.pane_id = Some(pane.pane_id.clone());
                host.attached = Some(attached_window.is_some());
                host.active_pane = Some(tmux.windows.contains_key(&pane_key));
                host.server = (!pane.server.is_empty()).then(|| pane.server.clone());
                host.label = format!("tmux {}:{}.{}", pane.session, pane.window, pane.pane);
            }
            if win.is_none()
                && let Some(aw) = attached_window
            {
                win = Some(aw);
            }
        }

        // Boomux BEFORE Herdr: shells launched inside Herdr inherit HERDR_* env;
        // when Boomux resolves a window, drop inherited Herdr hosts.
        if win.is_none()
            && let Some(b_idx) = hosts.iter().position(|h| h.kind == HostKind::Boomux)
            && let Some(client_win) = boomux_window_for(&hosts[b_idx], boomux_clients, hypr_clients)
        {
            win = Some(client_win.clone());
            hosts[b_idx].attached = Some(true);
            hosts.retain(|h| h.kind != HostKind::Herdr);
        }

        // Herdr: resolve client window if none yet, and ALWAYS set `attached = !!win`.
        if let Some(h_idx) = hosts.iter().position(|h| h.kind == HostKind::Herdr) {
            if win.is_none()
                && let Some(client_win) = herdr_window_for(&hosts[h_idx], herdr_clients)
            {
                win = Some(client_win.clone());
            }
            hosts[h_idx].attached = Some(win.is_some());
        }

        let mut session_ids =
            process_session_ids(pid, prov, &p.cmd, &env, &ctx.procs, proc_root);

        // Claude registry wins over heuristics for id, name, busy/blocked, background attachId.
        let mut session_name = String::new();
        let mut job_id = String::new();
        let mut registry_busy: Option<bool> = None;
        let mut registry_blocked = false;
        if prov == "claude"
            && let Some(reg) = claude_registry.get(&pid)
        {
            if !reg.session_id.is_empty() && !session_ids.contains(&reg.session_id) {
                session_ids.insert(0, reg.session_id.clone());
            }
            session_name = reg.name.clone();
            job_id = reg.job_id.clone();
            if reg.status == "busy" {
                registry_busy = Some(true);
            } else if reg.status == "idle" {
                registry_busy = Some(false);
            }
            registry_blocked = reg.state == "blocked";
            if reg.kind == "background" {
                if let Some(existing) = hosts.iter_mut().find(|h| h.kind == HostKind::Background) {
                    existing.label = "background · claude daemon".to_owned();
                    existing.attach_id = (!reg.job_id.is_empty()).then(|| reg.job_id.clone());
                } else {
                    hosts.push(SessionHost {
                        kind: HostKind::Background,
                        label: "background · claude daemon".to_owned(),
                        attach_id: (!reg.job_id.is_empty()).then(|| reg.job_id.clone()),
                        ..Default::default()
                    });
                }
            }
        }

        // Cursor IDE worker: mark unattended background + read newest transcript for chat id & busy.
        let mut transcript_busy: Option<bool> = None;
        if prov == "cursor" && cursor_is_worker(&p.cmd, &env) {
            hosts.push(SessionHost {
                kind: HostKind::Background,
                label: "background · cursor worker".to_owned(),
                ..Default::default()
            });
            let cursor_home = std::env::var_os("CURSOR_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| ctx.home.join(".cursor"));
            let (chat_id, chat_path) = cursor_current_chat(&cursor_home, &p.cwd);
            if !chat_id.is_empty() && !session_ids.contains(&chat_id) {
                session_ids.insert(0, chat_id);
            }
            if !chat_path.as_os_str().is_empty() {
                let tail = read_history_tail(&chat_path, MAX_FILE_BYTES).unwrap_or_default();
                transcript_busy = Some(cursor_transcript_busy(&tail));
            }
        }

        let (resources, sample) = sample_tree_with_gpu(
            pid,
            &ctx.procs,
            &state.resources,
            ctx.now,
            gpu_by_pid,
            proc_root,
        );
        next_raw_ticks.extend(sample.raw_ticks);

        // Hermes lease names the backend PID inside the launcher's process tree.
        if prov == "hermes" && !hermes_by_pid.is_empty() {
            for &child in &sample.pids {
                if let Some(id) = hermes_by_pid.get(&child) {
                    if !session_ids.contains(id) {
                        session_ids.insert(0, id.clone());
                    }
                    break;
                }
            }
        }

        let (window, args) = session_presentation(win.as_ref(), &p.cmd);
        let cwd = ui_string(&ctx.tilde(&p.cwd), 512);
        let project = Path::new(&p.cwd)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(|s| ui_string(s, 128))
            .unwrap_or_else(|| "/".to_owned());
        let started_at = ctx.procs.started_at_ms(p);
        let uptime_sec = ((ctx.now - started_at) as f64 / 1000.0).max(0.0);
        let primary_session = session_ids.first().cloned().unwrap_or_default();

        // Cap all host labels at 512 chars.
        for h in &mut hosts {
            h.label = ui_string(&h.label, 512);
        }

        drafts.push(SessionDraft {
            session: AiSession {
                provider: prov.to_owned(),
                pid,
                cwd,
                project,
                headless,
                model: command_model(&p.cmd).unwrap_or_default(),
                started_at,
                uptime_sec,
                session: primary_session,
                session_ids,
                name: ui_string(&session_name, 80),
                job_id: ui_string(&job_id, 128),
                hosts,
                window,
                args,
                resources: Some(resources),
                background: background_kind,
                ..Default::default()
            },
            registry_busy,
            registry_blocked,
            transcript_busy,
        });
    }

    // Update CPU tick baseline for the next tick.
    state.resources.prev_ticks = next_raw_ticks;
    state.resources.prev_ts = ctx.now;

    // Attribute `systemd-inhibit ... agent turn in progress` to nearest live session ancestor.
    let session_pids: HashSet<i32> = drafts.iter().map(|d| d.session.pid).collect();
    let mut turn_busy: HashSet<i32> = HashSet::new();
    for proc in ctx.procs.procs.values() {
        if !cmd_is_turn_inhibitor(&proc.cmd) {
            continue;
        }
        for anc in ancestors(proc.pid, &ctx.procs) {
            if session_pids.contains(&anc) {
                turn_busy.insert(anc);
                break;
            }
        }
    }

    // Busy & initial attention resolution.
    let mut sessions: Vec<AiSession> = Vec::with_capacity(drafts.len());
    for mut draft in drafts {
        let s = &mut draft.session;

        // A tmux window title belongs to the active pane; clear it for inactive panes.
        let tmux_inactive = s.hosts.iter().any(|h| {
            h.kind == HostKind::Tmux
                && h.attached == Some(true)
                && h.active_pane != Some(true)
        });
        if tmux_inactive
            && let Some(ref mut w) = s.window
        {
            w.title.clear();
        }

        let title_busy = s
            .window
            .as_ref()
            .is_some_and(|w| title_looks_busy(&w.title));
        s.busy = session_busy_state(
            &s.provider,
            draft.registry_busy,
            draft.transcript_busy,
            title_busy,
            turn_busy.contains(&s.pid),
        );
        if !s.busy
            && s.provider == "grok"
            && let Some(ref mut w) = s.window
            && title_looks_busy(&w.title)
        {
            w.title.clear();
        }

        if !s.busy {
            let win_title = s
                .window
                .as_ref()
                .map(|w| w.title.as_str())
                .unwrap_or("");
            let conflicts = s.git.as_ref().map(|g| g.conflicts).unwrap_or(0);
            let mut sig = attention_signal(win_title, conflicts);
            if draft.registry_blocked && sig.as_ref().is_none_or(|x| x.state == "done") {
                let detail = if !win_title.is_empty() {
                    win_title.to_owned()
                } else {
                    s.name.clone()
                };
                sig = Some(AttentionSignal {
                    state: "waiting",
                    reason: "Claude reports it is blocked on you".to_owned(),
                    action: "answer",
                    detail: ui_string(&detail, 512),
                });
            }
            if let Some(sig) = sig {
                s.attention = sig.state.to_owned();
                s.attention_reason = ui_string(&sig.reason, 512);
                s.attention_action = sig.action.to_owned();
                s.attention_detail = ui_string(&sig.detail, 512);
            }
        }

        sessions.push(draft.session);
    }

    // Sort newest startedAt first (matches liveSessions()).
    sessions.sort_by_key(|a| std::cmp::Reverse(a.started_at));

    // Fan out Grok Bot app sessions into per-bot cards using the persistence roster.
    if sessions.iter().any(|s| s.provider == "grok-bot") {
        let roster = read_grok_bot_roster(&ctx.home, ctx.now);
        attach_grok_bot_roster(&mut sessions, &roster);
    }

    sessions
}

/// `inferSessionIdsFromRecent`: fill missing session ids when exactly one live
/// session owns `(provider, cwd)` and an unowned prompt falls in `[startedAt-5s, startedAt+30m]`.
pub fn infer_session_ids_from_recent(sessions: &mut [AiSession], recent: &[RecentTask]) {
    let mut live_by_key: HashMap<(String, String), usize> = HashMap::new();
    let mut unresolved_by_key: HashMap<(String, String), Vec<usize>> = HashMap::new();
    let mut owned: HashSet<(String, String)> = HashSet::new();

    for (idx, session) in sessions.iter().enumerate() {
        let key = (session.provider.clone(), session.cwd.clone());
        *live_by_key.entry(key.clone()).or_insert(0) += 1;
        for id in &session.session_ids {
            let clean = clean_session_id(id);
            if !clean.is_empty() {
                owned.insert((session.provider.clone(), clean));
            }
        }
        if session.session_ids.is_empty() && !session.cwd.is_empty() && session.cwd != "/" {
            unresolved_by_key.entry(key).or_default().push(idx);
        }
    }

    for (key, group) in unresolved_by_key {
        if group.len() != 1 || live_by_key.get(&key).copied().unwrap_or(0) != 1 {
            continue;
        }
        let idx = group[0];
        let started_at = sessions[idx].started_at;
        let mut best: Option<(i64, String)> = None;
        for entry in recent {
            if entry.provider != key.0 || entry.project != key.1 {
                continue;
            }
            let id = clean_session_id(&entry.session);
            if id.is_empty() || owned.contains(&(entry.provider.clone(), id.clone())) {
                continue;
            }
            if entry.ts < started_at - 5000 || entry.ts > started_at + 30 * 60_000 {
                continue;
            }
            if best.as_ref().is_none_or(|(best_ts, _)| entry.ts < *best_ts) {
                best = Some((entry.ts, id));
            }
        }
        if let Some((_, id)) = best {
            sessions[idx].session = id.clone();
            sessions[idx].session_ids = vec![id];
        }
    }
}

/// `attachSessionTopics`: topic + topicAt from the newest recent prompts.
pub fn attach_session_topics(sessions: &mut [AiSession], recent: &[RecentTask]) {
    topics::attach_session_topics(sessions, recent);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc_table::{Proc, ProcTable};
    use std::sync::Arc;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn infer_session_ids_c3_c4_c5() {
        // C3: unique live session gets earliest matching prompt within window
        let mut s = vec![AiSession {
            provider: "claude".into(),
            cwd: "~/Work".into(),
            started_at: 1000,
            ..Default::default()
        }];
        let recent = vec![
            RecentTask { provider: "claude".into(), project: "~/Other".into(), ts: 3000, session: "wrong-project".into(), ..Default::default() },
            RecentTask { provider: "claude".into(), project: "~/Work".into(), ts: 2000, session: "session-right".into(), ..Default::default() },
            RecentTask { provider: "claude".into(), project: "~/Work".into(), ts: 5000, session: "session-later".into(), ..Default::default() },
        ];
        infer_session_ids_from_recent(&mut s, &recent);
        assert_eq!(s[0].session_ids, vec!["session-right"]);
        assert_eq!(s[0].session, "session-right");

        // C4: two live sessions in same provider + cwd -> refuse to infer
        let mut s2 = vec![
            AiSession { provider: "claude".into(), cwd: "~/Work".into(), started_at: 1000, ..Default::default() },
            AiSession { provider: "claude".into(), cwd: "~/Work".into(), started_at: 1500, ..Default::default() },
        ];
        infer_session_ids_from_recent(
            &mut s2,
            &[RecentTask { provider: "claude".into(), project: "~/Work".into(), ts: 2000, session: "session-ambiguous".into(), ..Default::default() }],
        );
        assert!(s2[0].session_ids.is_empty() && s2[1].session_ids.is_empty());

        // C5: never hand out an id another live agent owns
        let owned_id = "aaaaaaaa-bbbb-cccc-dddd-000000000001";
        let mut s3 = vec![
            AiSession {
                provider: "codex".into(),
                cwd: "~/p".into(),
                started_at: 1000,
                session: owned_id.into(),
                session_ids: vec![owned_id.into()],
                ..Default::default()
            },
            AiSession { provider: "codex".into(), cwd: "~/p".into(), started_at: 1000, ..Default::default() },
        ];
        infer_session_ids_from_recent(
            &mut s3,
            &[RecentTask { provider: "codex".into(), project: "~/p".into(), ts: 2000, session: owned_id.into(), ..Default::default() }],
        );
        assert!(s3[1].session_ids.is_empty());
    }

    #[test]
    fn assemble_sessions_boomux_precedence_herdr_attached_headless_isolation_and_subagents() {
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path().join("proc");
        // Headless codex exec has hostile environ that MUST NOT be read!
        std::fs::create_dir_all(proc_root.join("200")).unwrap();
        std::fs::write(
            proc_root.join("200/environ"),
            b"HERDR_ENV=1\0HERDR_PANE_ID=w1:p1\0TMUX=/tmp/t,1,0\0CODEX_THREAD_ID=11111111-1111-1111-1111-111111111111\0",
        )
        .unwrap();
        // Interactive claude in Boomux nested inside Herdr (inherited HERDR_* env)
        std::fs::create_dir_all(proc_root.join("300")).unwrap();
        std::fs::write(
            proc_root.join("300/environ"),
            b"HERDR_ENV=1\0HERDR_WORKSPACE_ID=w1\0HERDR_SOCKET_PATH=/tmp/h.sock\0BOOMUX_SHELL_ID=shell-12345678\0BOOMUX_SHELL_NAME=builder\0",
        )
        .unwrap();
        // Interactive claude inside Herdr sharing direct ancestor window (B9)
        std::fs::create_dir_all(proc_root.join("400")).unwrap();
        std::fs::write(
            proc_root.join("400/environ"),
            b"HERDR_ENV=1\0HERDR_WORKSPACE_ID=w2\0HERDR_PANE_ID=w2:p5\0",
        )
        .unwrap();

        let mut table = ProcTable { clk_tck: 100, boot_time_ms: 1_000_000, ..Default::default() };
        // Direct Herdr terminal window at pid 50
        table.procs.insert(50, Proc { pid: 50, ppid: 1, cmd: v(&["kitty"]), start_ticks: 10, ..Default::default() });
        // Headless codex exec (pid 200)
        table.procs.insert(200, Proc { pid: 200, ppid: 1, cmd: v(&["codex", "exec", "run"]), cwd: "/tmp/lane".into(), start_ticks: 200, ..Default::default() });
        // Subagent under pid 200 (pid 201) -> MUST be suppressed
        table.procs.insert(201, Proc { pid: 201, ppid: 200, cmd: v(&["claude", "-p", "sub"]), cwd: "/tmp/lane".into(), start_ticks: 210, ..Default::default() });
        // Boomux + inherited Herdr claude (pid 300)
        table.procs.insert(300, Proc { pid: 300, ppid: 1, cmd: v(&["claude"]), cwd: "/tmp/proj".into(), start_ticks: 300, ..Default::default() });
        // Herdr direct-ancestry claude (pid 400 under pid 50)
        table.procs.insert(400, Proc { pid: 400, ppid: 50, cmd: v(&["claude"]), cwd: "/tmp/hproj".into(), start_ticks: 400, ..Default::default() });
        // Grok with stuck busy title + systemd-inhibit turn inhibitor (pid 500 + 501)
        table.procs.insert(500, Proc { pid: 500, ppid: 50, cmd: v(&["grok"]), cwd: "/tmp/gproj".into(), start_ticks: 500, ..Default::default() });
        table.procs.insert(
            501,
            Proc {
                pid: 501,
                ppid: 500,
                cmd: v(&["systemd-inhibit", "--what=idle", "--who=grok", "--why=agent turn in progress", "sleep", "infinity"]),
                start_ticks: 505,
                ..Default::default()
            },
        );
        table.index_children();

        let mut ctx = CollectContext::for_home(tmp.path().to_path_buf(), 2_000_000);
        ctx.procs = Arc::new(table);

        let hypr_clients = vec![
            HyprClient { address: "0x50".into(), pid: 50, class: "kitty".into(), title: "🧠 Processing request.".into(), workspace: 1 },
            HyprClient { address: "0x99".into(), pid: 99, class: "kitty".into(), title: "boomux · builder".into(), workspace: 2 },
        ];
        let candidates = find_root_agent_pids(&ctx.procs);
        // Subagent 201 must be suppressed!
        assert!(!candidates.iter().any(|&(pid, _)| pid == 201));

        let mut state = SessionsState::default();
        let sessions = assemble_sessions(
            &ctx,
            &mut state,
            &candidates,
            &hypr_clients,
            &HashMap::new(),
            &TmuxState::default(),
            &[],
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &proc_root,
        );

        // Sorted newest startedAt first: 500, 400, 300, 200.
        let pids: Vec<i32> = sessions.iter().map(|s| s.pid).collect();
        assert_eq!(pids, vec![500, 400, 300, 200]);

        // Grok (500): busy via turn inhibitor.
        assert!(sessions[0].busy);

        // Herdr direct-ancestry claude (400): attached MUST be Some(true) (B9).
        assert_eq!(sessions[1].hosts.len(), 1);
        assert_eq!(sessions[1].hosts[0].kind, HostKind::Herdr);
        assert_eq!(sessions[1].hosts[0].attached, Some(true));

        // Boomux + inherited Herdr (300): Boomux resolved window 0x99 and dropped Herdr!
        assert_eq!(sessions[2].window.as_ref().map(|w| w.address.as_str()), Some("0x99"));
        assert_eq!(sessions[2].hosts.len(), 1);
        assert_eq!(sessions[2].hosts[0].kind, HostKind::Boomux);
        assert_eq!(sessions[2].hosts[0].attached, Some(true));

        // Headless codex exec (200): NEVER read environ -> no hosts, no env session id!
        assert!(sessions[3].headless);
        assert!(sessions[3].hosts.is_empty());
        assert!(sessions[3].session_ids.is_empty());
    }

    #[test]
    fn assemble_sessions_tmux_inactive_grok_sticky_and_claude_registry_blocked() {
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path().join("proc");
        std::fs::create_dir_all(proc_root.join("100")).unwrap();
        std::fs::write(proc_root.join("100/environ"), b"TMUX=/tmp/tmux/default,1,0\0TMUX_PANE=%7\0").unwrap();
        std::fs::create_dir_all(proc_root.join("200")).unwrap();
        std::fs::write(proc_root.join("200/environ"), b"").unwrap();
        std::fs::create_dir_all(proc_root.join("300")).unwrap();
        std::fs::write(proc_root.join("300/environ"), b"").unwrap();

        let mut table = ProcTable { clk_tck: 100, boot_time_ms: 1_000_000, ..Default::default() };
        table.procs.insert(10, Proc { pid: 10, ppid: 1, cmd: v(&["kitty"]), start_ticks: 10, ..Default::default() });
        table.procs.insert(20, Proc { pid: 20, ppid: 1, cmd: v(&["claude bg-pty-host"]), start_ticks: 20, ..Default::default() });
        // 100: codex in attached tmux session, but NOT the active pane
        table.procs.insert(100, Proc { pid: 100, ppid: 1, cmd: v(&["codex"]), cwd: "/tmp/t".into(), start_ticks: 100, ..Default::default() });
        // 200: idle grok whose terminal title still says "🧠 Processing request."
        table.procs.insert(200, Proc { pid: 200, ppid: 10, cmd: v(&["grok"]), cwd: "/tmp/g".into(), start_ticks: 200, ..Default::default() });
        // 300: background claude reported idle + blocked by `claude agents --json`
        table.procs.insert(300, Proc { pid: 300, ppid: 20, cmd: v(&["claude"]), cwd: "/tmp/c".into(), start_ticks: 300, ..Default::default() });
        table.index_children();

        let mut ctx = CollectContext::for_home(tmp.path().to_path_buf(), 2_000_000);
        ctx.procs = Arc::new(table);

        let win_kitty = HyprClient { address: "0x10".into(), pid: 10, class: "kitty".into(), title: "🧠 Processing request.".into(), workspace: 1 };
        let tmux = TmuxState {
            panes: vec![multiplexers::TmuxPane {
                pid: 999,
                pane_id: "%7".into(),
                session: "work".into(),
                window: "1".into(),
                pane: "0".into(),
                cwd: "/tmp/t".into(),
                active: false,
                server: "/tmp/tmux/default".into(),
            }],
            // Attached to session `work`, but on a DIFFERENT pane (%9, not %7)
            windows: HashMap::from([
                ("/tmp/tmux/default\0work".into(), win_kitty.clone()),
                ("/tmp/tmux/default\0pane\0%9".into(), win_kitty.clone()),
            ]),
        };
        let claude_reg = HashMap::from([(
            300,
            ClaudeAgent {
                pid: 300,
                session_id: "2f866b35-c6d5-4204-a546-7d13608ae3ce".into(),
                job_id: "2f866b35".into(),
                kind: "background".into(),
                name: "Nightly audit".into(),
                status: "idle".into(),
                state: "blocked".into(),
                cwd: "/tmp/c".into(),
            },
        )]);

        let candidates = find_root_agent_pids(&ctx.procs);
        let mut state = SessionsState::default();
        let sessions = assemble_sessions(
            &ctx,
            &mut state,
            &candidates,
            &[win_kitty],
            &HashMap::new(),
            &tmux,
            &[],
            &[],
            &claude_reg,
            &HashMap::new(),
            &proc_root,
        );

        let by_pid: HashMap<i32, &AiSession> = sessions.iter().map(|s| (s.pid, s)).collect();
        // 100: inactive tmux pane -> title cleared -> NOT busy
        assert!(!by_pid[&100].busy);
        assert_eq!(by_pid[&100].window.as_ref().unwrap().title, "");
        assert_eq!(by_pid[&100].hosts[0].active_pane, Some(false));
        assert_eq!(by_pid[&100].hosts[0].attached, Some(true));

        // 200: idle grok -> sticky busy title cleared -> NOT busy
        assert!(!by_pid[&200].busy);
        assert_eq!(by_pid[&200].window.as_ref().unwrap().title, "");

        // 300: background claude -> registry blocked + attachId + background kind
        assert!(!by_pid[&300].busy);
        assert_eq!(by_pid[&300].name, "Nightly audit");
        assert_eq!(by_pid[&300].job_id, "2f866b35");
        assert_eq!(by_pid[&300].background, "claude");
        assert_eq!(by_pid[&300].attention, "waiting");
        assert_eq!(by_pid[&300].attention_reason, "Claude reports it is blocked on you");
        assert_eq!(by_pid[&300].hosts[0].kind, HostKind::Background);
        assert_eq!(by_pid[&300].hosts[0].attach_id.as_deref(), Some("2f866b35"));
    }
}
