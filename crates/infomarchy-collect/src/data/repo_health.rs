//! Git state per repo (`parseGitStatus`, `parseDiffNumstat`, `parseCommitSummary`),
//! WHAT CHANGED fingerprints + `/quant/` 5-min file cache (`repostate-cache.json`),
//! CI via `gh run list` (`prev.ciByRepo`, 10-min TTL), `projectHealth`,
//! `workspaceGroups`, `repoCollisions`, and usage forecast helpers (`ai-ops.ts`).

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, UNIX_EPOCH};

use chrono::DateTime;
use indexmap::IndexMap;
use infomarchy_core::redact::ui_string;
use infomarchy_core::repo::{AgentRef, RepoCollision, RepoHealth, WorkspaceGroup};
use infomarchy_core::session::{CiState, GitState, RepoChanges, WindowRef};
use infomarchy_core::AiSession;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::context::CollectContext;
use crate::data::github::{github_repo_from_remote, which_in_path};

pub const MAX_REPO_CWDS: usize = 24;
pub const QUANT_CACHE_TTL_MS: i64 = 300_000;
pub const CI_CACHE_TTL_MS: i64 = 10 * 60 * 1000;
const REPO_CACHE_FILE: &str = "repostate-cache.json";
const MAX_CMD_STDOUT: usize = 1024 * 1024;
const KILL_GRACE_MS: u64 = 250;

pub const GIT_OBSERVE_FLAGS: &[&str] = &[
    "-c", "core.fsmonitor=false",
    "-c", "core.hooksPath=/dev/null",
    "-c", "diff.external=",
    "-c", "credential.helper=",
    "-c", "core.quotePath=off",
];

static RE_BRANCH_AB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\+(\d+)\s+-(\d+)").unwrap());
static RE_NUMSTAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+|-)\t(\d+|-)\t(.+)$").unwrap());
static RE_HEX_7_64: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[0-9a-f]{7,64}$").unwrap());
static RE_HEX_7_16: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[0-9a-f]{7,16}$").unwrap());
static RE_DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+$").unwrap());
static RE_TEST_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(^|/)(test|tests|spec|specs)(/|\.)|\.(test|spec)\.").unwrap());
static RE_CI_STATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z_]+$").unwrap());
static RE_CI_BLOCKED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)failure|failed|cancelled|timed_out|action_required").unwrap());
static RE_CI_RUNNING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)queued|in_progress|pending|requested|waiting").unwrap());
static RE_HEX_ADDR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^0x[0-9a-f]+$").unwrap());
static RE_WEEK_WIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)week|7-day").unwrap());
static RE_SESSION_WIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)session|5-hour").unwrap());

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffSummary {
    pub files: u32,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitSummary {
    pub hash: String,
    pub short: String,
    pub committed_at: i64,
    pub subject: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RepoStateResult {
    pub root: String,
    pub state: Option<GitState>,
    pub changes: Option<RepoChanges>,
    pub ci: Option<CiState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RepoCacheEntry {
    at: i64,
    value: RepoStateResult,
}

fn bounded_path(value: &str) -> String {
    value
        .chars()
        .map(|c| if (c as u32) < 0x20 || c as u32 == 0x7f { ' ' } else { c })
        .take(180)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Exact port of `parseGitStatus(text)` from `ai-ops.ts`.
pub fn parse_git_status(text: &str) -> Option<GitState> {
    if text.trim().is_empty() {
        return None;
    }
    let mut state = GitState::default();
    for line in text.split('\n') {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            state.branch = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("# branch.upstream ") {
            state.upstream = rest.trim().to_owned();
        } else if line.starts_with("# branch.ab ") {
            if let Some(caps) = RE_BRANCH_AB.captures(line) {
                state.ahead = caps[1].parse().unwrap_or(0);
                state.behind = caps[2].parse().unwrap_or(0);
            }
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            state.dirty += 1;
            let fields: Vec<&str> = line.split(' ').collect();
            let xy = fields.get(1).copied().unwrap_or("..");
            if !xy.starts_with('.') {
                state.staged += 1;
            }
            let skip = if line.starts_with('2') { 9 } else { 8 };
            let raw_path = fields.get(skip..).map(|s| s.join(" ")).unwrap_or_default();
            let first_tab = raw_path.split('\t').next().unwrap_or("");
            let path = bounded_path(first_tab);
            if !path.is_empty() && state.files.len() < 12 && !state.files.contains(&path) {
                state.files.push(path);
            }
        } else if let Some(rest) = line.strip_prefix("? ") {
            state.dirty += 1;
            state.untracked += 1;
            let path = bounded_path(rest);
            if !path.is_empty() && state.files.len() < 12 && !state.files.contains(&path) {
                state.files.push(path);
            }
        } else if line.starts_with("u ") {
            state.dirty += 1;
            state.conflicts += 1;
            let fields: Vec<&str> = line.split(' ').collect();
            let raw_path = fields.get(10..).map(|s| s.join(" ")).unwrap_or_default();
            let path = bounded_path(&raw_path);
            if !path.is_empty() && state.files.len() < 12 && !state.files.contains(&path) {
                state.files.push(path);
            }
        }
    }
    if !state.branch.is_empty() || state.dirty > 0 { Some(state) } else { None }
}

/// Exact port of `parseDiffNumstat(text)` from `ai-ops.ts`.
pub fn parse_diff_numstat(text: &str) -> DiffSummary {
    let mut summary = DiffSummary::default();
    for line in text.split('\n') {
        let Some(caps) = RE_NUMSTAT.captures(line) else { continue };
        summary.files += 1;
        if &caps[1] != "-" {
            summary.additions = summary.additions.saturating_add(caps[1].parse().unwrap_or(0));
        }
        if &caps[2] != "-" {
            summary.deletions = summary.deletions.saturating_add(caps[2].parse().unwrap_or(0));
        }
    }
    summary
}

/// Exact port of `parseCommitSummary(text)` from `ai-ops.ts`.
pub fn parse_commit_summary(text: &str) -> Option<CommitSummary> {
    let trimmed = text.trim();
    let mut parts = trimmed.split('\t');
    let hash = parts.next().unwrap_or("");
    let short = parts.next().unwrap_or("");
    let seconds = parts.next().unwrap_or("");
    let subject_parts: Vec<&str> = parts.collect();
    if !RE_HEX_7_64.is_match(hash) || !RE_HEX_7_16.is_match(short) || !RE_DIGITS.is_match(seconds) {
        return None;
    }
    let secs: i64 = seconds.parse().ok()?;
    let committed_at = secs.checked_mul(1000)?;
    if committed_at <= 0 {
        return None;
    }
    let subject: String = subject_parts.join(" ").chars().take(120).collect();
    Some(CommitSummary {
        hash: hash.to_owned(),
        short: short.to_owned(),
        committed_at,
        subject,
    })
}

/// Build the exact observational git argv (`core.fsmonitor=false`, `core.hooksPath=/dev/null`, etc.).
pub fn observational_git_command(cwd: &str, args: &[&str]) -> Vec<String> {
    let mut cmd = Vec::with_capacity(3 + GIT_OBSERVE_FLAGS.len() + args.len());
    cmd.push("git".into());
    cmd.push("-C".into());
    cmd.push(cwd.to_owned());
    cmd.extend(GIT_OBSERVE_FLAGS.iter().map(|s| (*s).to_owned()));
    cmd.extend(args.iter().map(|s| (*s).to_owned()));
    cmd
}

/// Build the sanitized env for observational git (overriding caller's `GIT_CONFIG_GLOBAL`).
pub fn observational_git_env(base: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = base.into_iter().collect();
    env.insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
    env.insert("GIT_CONFIG_SYSTEM".into(), "/dev/null".into());
    env.insert("GIT_OPTIONAL_LOCKS".into(), "0".into());
    env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
    env
}

async fn run_observational_git(cwd: &str, args: &[&str], timeout_ms: u64) -> String {
    let argv = observational_git_command(cwd, args);
    let env = observational_git_env(std::env::vars());
    run_argv_with_env(&argv, Some(&env), Duration::from_millis(timeout_ms)).await
}

async fn run_argv_with_env(
    argv: &[String],
    env: Option<&BTreeMap<String, String>>,
    timeout: Duration,
) -> String {
    let Some((prog, args)) = argv.split_first() else { return String::new() };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    if let Some(map) = env {
        cmd.env_clear();
        cmd.envs(map);
    }
    let Ok(mut child) = cmd.spawn() else { return String::new() };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return String::new();
    };
    let read_fut = async {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match stdout.read(&mut chunk).await {
                Ok(0) => return Some(buf),
                Ok(n) => {
                    if buf.len().saturating_add(n) > MAX_CMD_STDOUT {
                        return None;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                Err(_) => return None,
            }
        }
    };

    match tokio::time::timeout(timeout, read_fut).await {
        Ok(Some(bytes)) => {
            let _ = tokio::time::timeout(Duration::from_millis(KILL_GRACE_MS), child.wait()).await;
            terminate_child(&mut child).await;
            String::from_utf8_lossy(&bytes).into_owned()
        }
        _ => {
            terminate_child(&mut child).await;
            String::new()
        }
    }
}

async fn terminate_child(child: &mut tokio::process::Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    if let Some(pid) = child.id() {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), nix::sys::signal::Signal::SIGTERM);
    }
    if tokio::time::timeout(Duration::from_millis(KILL_GRACE_MS), child.wait()).await.is_ok() {
        return;
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_millis(KILL_GRACE_MS), child.wait()).await;
}

fn expand_home(cwd: &str, home: &Path) -> String {
    if cwd == "~" {
        home.to_string_lossy().into_owned()
    } else if let Some(rest) = cwd.strip_prefix("~/") {
        home.join(rest).to_string_lossy().into_owned()
    } else {
        cwd.to_owned()
    }
}

async fn github_ci_state(
    ctx: &CollectContext,
    abs_cwd: &str,
    previous: Option<CiState>,
) -> CiState {
    if let Some(ref prev) = previous
        && prev.checked_at > 0
        && ctx.now >= prev.checked_at
        && ctx.now - prev.checked_at < CI_CACHE_TTL_MS
    {
        return prev.clone();
    }
    let fallback = |prev: Option<CiState>| match prev {
        Some(mut p) => {
            p.checked_at = ctx.now;
            p.stale = true;
            p
        }
        None => CiState { state: "unavailable".into(), checked_at: ctx.now, ..Default::default() },
    };

    if ctx.env.skip_github || !which_in_path("gh") {
        return fallback(previous);
    }
    let origin = run_observational_git(abs_cwd, &["remote", "get-url", "origin"], 700).await;
    let repo = github_repo_from_remote(&origin);
    if repo.is_empty() {
        return fallback(previous);
    }
    let argv = vec![
        "gh".into(),
        "run".into(),
        "list".into(),
        "--repo".into(),
        repo,
        "--limit".into(),
        "1".into(),
        "--json".into(),
        "status,conclusion,name,headSha,updatedAt".into(),
    ];
    let output = run_argv_with_env(&argv, None, Duration::from_millis(1800)).await;
    let parsed: Option<serde_json::Value> = serde_json::from_str(&output).ok();
    let latest = parsed.as_ref().and_then(|v| v.as_array()).and_then(|a| a.first()).and_then(|v| v.as_object());
    if let Some(obj) = latest {
        let state = obj
            .get("conclusion")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| obj.get("status").and_then(|v| v.as_str()))
            .unwrap_or("")
            .to_ascii_lowercase();
        if RE_CI_STATE.is_match(&state) {
            let head_raw = obj.get("headSha").and_then(|v| v.as_str()).unwrap_or("");
            return CiState {
                state,
                name: ui_string(obj.get("name").and_then(|v| v.as_str()).unwrap_or(""), 80),
                head_sha: if RE_HEX_7_64.is_match(head_raw) { head_raw.to_owned() } else { String::new() },
                updated_at: ui_string(obj.get("updatedAt").and_then(|v| v.as_str()).unwrap_or(""), 40),
                checked_at: ctx.now,
                stale: false,
            };
        }
    }
    fallback(previous)
}

async fn repo_state_live(
    ctx: &CollectContext,
    abs_cwd: &str,
    prev_ci: Option<CiState>,
) -> RepoStateResult {
    if abs_cwd.is_empty() {
        return RepoStateResult::default();
    }
    let (root_out, status_out, diff_out, commit_out, ci) = tokio::join!(
        run_observational_git(abs_cwd, &["rev-parse", "--show-toplevel"], 700),
        run_observational_git(abs_cwd, &["status", "--porcelain=v2", "--branch"], 900),
        run_observational_git(abs_cwd, &["diff", "--no-ext-diff", "--no-textconv", "--numstat", "HEAD", "--"], 900),
        run_observational_git(abs_cwd, &["log", "-1", "--format=%H%x09%h%x09%ct%x09%s"], 700),
        github_ci_state(ctx, abs_cwd, prev_ci),
    );
    let root = root_out.trim().to_owned();
    let state = parse_git_status(&status_out);
    let stats = parse_diff_numstat(&diff_out);
    let commit = parse_commit_summary(&commit_out);

    let base_dir = if root.is_empty() { PathBuf::from(abs_cwd) } else { PathBuf::from(&root) };
    let files = state.as_ref().map(|s| s.files.clone()).unwrap_or_default();
    let stamps: Vec<u128> = files
        .iter()
        .take(12)
        .map(|f| {
            std::fs::symlink_metadata(base_dir.join(f))
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis())
                .unwrap_or(0)
        })
        .collect();

    let commit_hash = commit.as_ref().map(|c| c.hash.as_str()).unwrap_or("");
    let fp_payload = serde_json::json!([commit_hash, status_out, diff_out, stamps]).to_string();
    let fingerprint = bun_hash(fp_payload.as_bytes()).to_string();

    let changes = if state.is_some() || commit.is_some() {
        let test_files = files.iter().filter(|f| RE_TEST_FILE.is_match(f)).count() as u32;
        Some(RepoChanges {
            fingerprint,
            count: state.as_ref().map(|s| s.dirty).unwrap_or(0),
            staged: state.as_ref().map(|s| s.staged).unwrap_or(0),
            untracked: state.as_ref().map(|s| s.untracked).unwrap_or(0),
            files,
            test_files,
            additions: stats.additions,
            deletions: stats.deletions,
            head: commit.as_ref().map(|c| c.hash.clone()).unwrap_or_default(),
            head_short: commit.as_ref().map(|c| c.short.clone()).unwrap_or_default(),
            commit_subject: commit.as_ref().map(|c| c.subject.clone()).unwrap_or_default(),
            committed_at: commit.as_ref().map(|c| c.committed_at).unwrap_or(0),
        })
    } else {
        None
    };

    RepoStateResult { root, state, changes, ci: Some(ci) }
}

fn load_repo_cache(state_dir: &Path) -> HashMap<String, RepoCacheEntry> {
    let path = state_dir.join(REPO_CACHE_FILE);
    let flags = nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits();
    let Ok(file) = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(&path) else {
        return HashMap::new();
    };
    let Ok(meta) = file.metadata() else { return HashMap::new() };
    if !meta.is_file() || meta.len() > 8 * 1024 * 1024 {
        return HashMap::new();
    }
    let mut buf = Vec::new();
    if file.take(8 * 1024 * 1024 + 1).read_to_end(&mut buf).is_err() || buf.len() > 8 * 1024 * 1024 {
        return HashMap::new();
    }
    serde_json::from_slice(&buf).unwrap_or_default()
}

fn flush_repo_cache(state_dir: &Path, cache: &HashMap<String, RepoCacheEntry>, now: i64) {
    let cutoff = now - QUANT_CACHE_TTL_MS;
    let kept: BTreeMap<&String, &RepoCacheEntry> = cache.iter().filter(|(_, v)| v.at >= cutoff).collect();
    if let Ok(json) = serde_json::to_string(&kept) {
        let _ = crate::util::write_private_state_file(state_dir, REPO_CACHE_FILE, &json);
    }
}

/// Attach `repo_root`, `git`, `changes`, `ci` to each session (up to 24 distinct
/// cwds per tick, using 5-min `repostate-cache.json` for `/quant/` paths).
pub async fn attach_repo_state(ctx: &CollectContext, sessions: &mut [AiSession]) {
    let mut ci_cache = serde_json::Map::new();
    attach_repo_state_with_cache(ctx, sessions, &mut ci_cache).await;
}

/// Same as [`attach_repo_state`] while sharing & updating `prev.ci_by_repo`.
pub async fn attach_repo_state_with_cache(
    ctx: &CollectContext,
    sessions: &mut [AiSession],
    ci_by_repo: &mut serde_json::Map<String, serde_json::Value>,
) {
    // Collect up to MAX_REPO_CWDS distinct non-empty cwds (skip Grok Bot rows with empty cwd)
    let mut distinct_cwds: Vec<String> = Vec::new();
    for s in sessions.iter() {
        if s.cwd.is_empty() {
            continue;
        }
        let abs = expand_home(&s.cwd, &ctx.home);
        if !abs.is_empty() && !distinct_cwds.contains(&abs) {
            distinct_cwds.push(abs);
            if distinct_cwds.len() >= MAX_REPO_CWDS {
                break;
            }
        }
    }
    if distinct_cwds.is_empty() {
        return;
    }

    let mut quant_cache = load_repo_cache(&ctx.state_dir);
    let mut cache_dirty = false;
    let mut to_fetch: Vec<(String, Option<CiState>)> = Vec::new();
    let mut results: HashMap<String, RepoStateResult> = HashMap::new();

    for abs_cwd in &distinct_cwds {
        if abs_cwd.contains("/quant/")
            && let Some(hit) = quant_cache.get(abs_cwd)
            && ctx.now >= hit.at
            && ctx.now - hit.at < QUANT_CACHE_TTL_MS
        {
            results.insert(abs_cwd.clone(), hit.value.clone());
            continue;
        }
        let prev_ci = ci_by_repo
            .get(abs_cwd)
            .and_then(|v| serde_json::from_value::<CiState>(v.clone()).ok());
        to_fetch.push((abs_cwd.clone(), prev_ci));
    }

    let fetched = futures::future::join_all(to_fetch.into_iter().map(|(cwd, prev_ci)| async move {
        let res = repo_state_live(ctx, &cwd, prev_ci).await;
        (cwd, res)
    }))
    .await;

    for (abs_cwd, res) in fetched {
        if let Some(ref ci) = res.ci
            && let Ok(val) = serde_json::to_value(ci)
        {
            ci_by_repo.insert(abs_cwd.clone(), val);
        }
        if abs_cwd.contains("/quant/") {
            quant_cache.insert(abs_cwd.clone(), RepoCacheEntry { at: ctx.now, value: res.clone() });
            cache_dirty = true;
        }
        results.insert(abs_cwd, res);
    }

    if cache_dirty {
        flush_repo_cache(&ctx.state_dir, &quant_cache, ctx.now);
    }

    for s in sessions.iter_mut() {
        if s.cwd.is_empty() {
            continue;
        }
        let abs = expand_home(&s.cwd, &ctx.home);
        let Some(res) = results.get(&abs) else { continue };
        s.repo_root = if res.root.is_empty() { String::new() } else { ctx.tilde(&res.root) };
        s.git = res.state.clone();
        s.changes = res.changes.clone();
        s.ci = res.ci.clone();
    }
}

/// Exact port of `repoCollisions(sessions)` from `ai-ops.ts`.
pub fn repo_collisions(sessions: &[AiSession]) -> Vec<RepoCollision> {
    let mut by_root: IndexMap<&str, Vec<&AiSession>> = IndexMap::new();
    for s in sessions {
        if s.repo_root.is_empty() {
            continue;
        }
        by_root.entry(s.repo_root.as_str()).or_default().push(s);
    }
    by_root
        .into_iter()
        .filter(|(_, group)| group.len() > 1)
        .map(|(repo, group)| RepoCollision {
            repo: repo.to_owned(),
            project: group[0].project.clone(),
            agents: group
                .into_iter()
                .map(|s| AgentRef { provider: s.provider.clone(), pid: s.pid, ..Default::default() })
                .collect(),
        })
        .collect()
}

/// Exact port of `projectHealth(sessions)` from `ai-ops.ts`.
pub fn project_health(sessions: &[AiSession]) -> Vec<RepoHealth> {
    let mut groups: IndexMap<&str, Vec<&AiSession>> = IndexMap::new();
    for s in sessions {
        let key = if !s.repo_root.is_empty() { s.repo_root.as_str() } else { s.cwd.as_str() };
        if key.is_empty() {
            continue;
        }
        groups.entry(key).or_default().push(s);
    }
    let mut rows: Vec<RepoHealth> = groups
        .into_iter()
        .map(|(key, group)| {
            let first = group[0];
            let git = first.git.clone();
            let ci = first.ci.clone();
            let ci_state = ci.as_ref().map(|c| c.state.to_ascii_lowercase()).unwrap_or_default();
            let status = match &git {
                None => "unknown",
                Some(g) if g.conflicts > 0 || RE_CI_BLOCKED.is_match(&ci_state) => "blocked",
                Some(_) if RE_CI_RUNNING.is_match(&ci_state) => "running",
                Some(g) if g.behind > 0 => "behind",
                Some(g) if g.dirty > 0 => "changed",
                Some(_) => "healthy",
            };
            let project = if !first.project.is_empty() {
                first.project.clone()
            } else {
                key.rsplit('/').next().filter(|p| !p.is_empty()).unwrap_or(key).to_owned()
            };
            let agents = group
                .into_iter()
                .map(|s| AgentRef {
                    provider: s.provider.clone(),
                    pid: s.pid,
                    window: s.window.as_ref().map(|w| WindowRef {
                        address: w.address.clone(),
                        workspace: w.workspace,
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .collect();
            RepoHealth {
                key: key.to_owned(),
                project,
                cwd: if !first.cwd.is_empty() { first.cwd.clone() } else { key.to_owned() },
                repo_root: if !first.repo_root.is_empty() { first.repo_root.clone() } else { key.to_owned() },
                provider: first.provider.clone(),
                git,
                changes: first.changes.clone(),
                ci,
                status: status.to_owned(),
                agents,
            }
        })
        .collect();

    let rank = |s: &str| -> u8 {
        match s {
            "blocked" => 0,
            "running" => 1,
            "behind" => 2,
            "changed" => 3,
            "healthy" => 4,
            "unknown" => 5,
            _ => 9,
        }
    };
    rows.sort_by(|a, b| {
        rank(&a.status)
            .cmp(&rank(&b.status))
            .then_with(|| a.project.to_lowercase().cmp(&b.project.to_lowercase()))
            .then_with(|| a.project.cmp(&b.project))
    });
    rows
}

/// Bit-exact `Bun.hash(str)` (wyhash final4, 64-bit, seed 0) so existing
/// `seenChanges` fingerprints in `dashboard.json` remain valid across TS/Rust.
pub fn bun_hash(data: &[u8]) -> u64 {
    const SECRET: [u64; 4] = [
        0xa076_1d64_78bd_642f,
        0xe703_7ed1_a0b4_28db,
        0x8ebc_6af0_9c88_c6e3,
        0x5899_65cc_7537_4cc3,
    ];
    #[inline]
    fn wymum(a: u64, b: u64) -> (u64, u64) {
        let r = u128::from(a) * u128::from(b);
        (r as u64, (r >> 64) as u64)
    }
    #[inline]
    fn wymix(a: u64, b: u64) -> u64 {
        let (lo, hi) = wymum(a, b);
        lo ^ hi
    }
    #[inline]
    fn wyr8(b: &[u8], i: usize) -> u64 {
        u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
    }
    #[inline]
    fn wyr4(b: &[u8], i: usize) -> u64 {
        u64::from(u32::from_le_bytes(b[i..i + 4].try_into().unwrap()))
    }
    #[inline]
    fn wyr3(b: &[u8], i: usize, k: usize) -> u64 {
        (u64::from(b[i]) << 16) | (u64::from(b[i + (k >> 1)]) << 8) | u64::from(b[i + k - 1])
    }

    let mut seed = wymix(SECRET[0], SECRET[1]);
    let n = data.len();
    let (a, b): (u64, u64) = if n <= 16 {
        if n >= 4 {
            let off = (n >> 3) << 2;
            (
                (wyr4(data, 0) << 32) | wyr4(data, off),
                (wyr4(data, n - 4) << 32) | wyr4(data, n - 4 - off),
            )
        } else if n > 0 {
            (wyr3(data, 0, n), 0)
        } else {
            (0, 0)
        }
    } else {
        let mut i = n;
        let mut p = 0usize;
        if i > 48 {
            let mut see1 = seed;
            let mut see2 = seed;
            while i > 48 {
                seed = wymix(wyr8(data, p) ^ SECRET[1], wyr8(data, p + 8) ^ seed);
                see1 = wymix(wyr8(data, p + 16) ^ SECRET[2], wyr8(data, p + 24) ^ see1);
                see2 = wymix(wyr8(data, p + 32) ^ SECRET[3], wyr8(data, p + 40) ^ see2);
                p += 48;
                i -= 48;
            }
            seed ^= see1 ^ see2;
        }
        while i > 16 {
            seed = wymix(wyr8(data, p) ^ SECRET[1], wyr8(data, p + 8) ^ seed);
            p += 16;
            i -= 16;
        }
        (wyr8(data, n - 16), wyr8(data, n - 8))
    };

    let (lo, hi) = wymum(a ^ SECRET[1], b ^ seed);
    wymix(lo ^ SECRET[0] ^ (n as u64), hi ^ SECRET[1])
}

/// Exact port of `workspaceGroups(sessions)` from `ai-ops.ts`.
pub fn workspace_groups(sessions: &[AiSession]) -> Vec<WorkspaceGroup> {
    let mut groups: BTreeMap<i32, Vec<AgentRef>> = BTreeMap::new();
    for s in sessions {
        let Some(win) = &s.window else { continue };
        if win.workspace < 1 || !RE_HEX_ADDR.is_match(&win.address) {
            continue;
        }
        groups.entry(win.workspace).or_default().push(AgentRef {
            provider: s.provider.clone(),
            pid: s.pid,
            window: None,
            address: Some(win.address.clone()),
            started_at: Some(s.started_at),
        });
    }
    groups
        .into_iter()
        .map(|(workspace, mut agents)| {
            agents.sort_by_key(|a| std::cmp::Reverse(a.started_at.unwrap_or(0)));
            WorkspaceGroup { workspace, agents }
        })
        .collect()
}

/// `resourceDelta(currentTicks, previousTicks, elapsedSec)` from `ai-ops.ts`.
pub fn resource_delta(current_ticks: f64, previous_ticks: f64, elapsed_sec: f64) -> Option<f64> {
    if !current_ticks.is_finite()
        || !previous_ticks.is_finite()
        || !elapsed_sec.is_finite()
        || current_ticks < previous_ticks
        || elapsed_sec < 1.0
    {
        return None;
    }
    Some((current_ticks - previous_ticks) / elapsed_sec)
}

/// `usageWindowMs(label)` from `ai-ops.ts`.
pub fn usage_window_ms(label: &str) -> i64 {
    if RE_WEEK_WIN.is_match(label) {
        7 * 86_400_000
    } else if RE_SESSION_WIN.is_match(label) {
        5 * 3_600_000
    } else {
        0
    }
}

/// `forecastPercent(used, remainingMs, windowMs)` from `ai-ops.ts`.
pub fn forecast_percent(used: f64, remaining_ms: f64, window_ms: f64) -> Option<f64> {
    let elapsed = window_ms - remaining_ms;
    if !used.is_finite()
        || !remaining_ms.is_finite()
        || !window_ms.is_finite()
        || used < 0.0
        || remaining_ms < 0.0
        || window_ms <= 0.0
        || elapsed < window_ms * 0.03
    {
        return None;
    }
    Some((used * window_ms / elapsed).max(0.0))
}

/// `limitForecast(label, percent, resetsAt, stamp)` from `ai-ops.ts`.
pub fn limit_forecast(label: &str, percent: f64, resets_at: &str, stamp_ms: i64) -> Option<f64> {
    let duration = usage_window_ms(label);
    if duration <= 0 {
        return None;
    }
    let reset_ms = DateTime::parse_from_rfc3339(resets_at).ok()?.timestamp_millis();
    let remaining = (reset_ms - stamp_ms) as f64;
    forecast_percent(percent, remaining, duration as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    #[test]
    fn parses_git_status_numstat_and_commit() {
        let st = parse_git_status(
            "# branch.head feature\n\
             # branch.upstream origin/feature\n\
             # branch.ab +2 -1\n\
             1 .M N... 100644 100644 100644 a b src/file.ts\n\
             1 M. N... 100644 100644 100644 a b staged.ts\n\
             ? new test.ts\n\
             u UU N... 100644 100644 100644 100644 a b c conflict.ts\n",
        )
        .unwrap();
        assert_eq!(st.branch, "feature");
        assert_eq!(st.upstream, "origin/feature");
        assert_eq!(st.ahead, 2);
        assert_eq!(st.behind, 1);
        assert_eq!(st.dirty, 4);
        assert_eq!(st.staged, 1);
        assert_eq!(st.untracked, 1);
        assert_eq!(st.conflicts, 1);
        assert_eq!(st.files, vec!["src/file.ts", "staged.ts", "new test.ts", "conflict.ts"]);
        assert!(parse_git_status("   \n").is_none());

        assert_eq!(
            parse_diff_numstat("12\t3\tsrc/a.ts\n-\t-\tasset.png\n4\t0\ttest/a.test.ts\n"),
            DiffSummary { files: 3, additions: 16, deletions: 3 }
        );

        assert_eq!(
            parse_commit_summary("abcdef0123456789\tabcdef0\t1787920000\tfeat: add operations intelligence\n"),
            Some(CommitSummary {
                hash: "abcdef0123456789".into(),
                short: "abcdef0".into(),
                committed_at: 1_787_920_000_000,
                subject: "feat: add operations intelligence".into(),
            })
        );
        assert!(parse_commit_summary("not-a-commit").is_none());
        assert!(parse_commit_summary("abcdef0\tabcdef0\t\tmissing timestamp").is_none());
        assert!(parse_commit_summary("abcdef0\tabcdef0\t-1\tpre-epoch timestamp").is_none());
    }

    #[test]
    fn collisions_health_workspaces_deltas_and_forecasts() {
        let collisions = repo_collisions(&[
            AiSession { repo_root: "/work/a".into(), project: "a".into(), provider: "claude".into(), pid: 1, ..Default::default() },
            AiSession { repo_root: "/work/a".into(), project: "a".into(), provider: "codex".into(), pid: 2, ..Default::default() },
            AiSession { repo_root: "/work/b".into(), project: "b".into(), provider: "grok".into(), pid: 3, ..Default::default() },
        ]);
        assert_eq!(collisions.len(), 1);
        assert_eq!(collisions[0].agents.len(), 2);

        let projects = project_health(&[
            AiSession {
                repo_root: "/work/clean".into(),
                cwd: "/work/clean".into(),
                project: "clean".into(),
                provider: "codex".into(),
                pid: 1,
                git: Some(GitState { branch: "main".into(), ..Default::default() }),
                ci: Some(CiState { state: "success".into(), ..Default::default() }),
                ..Default::default()
            },
            AiSession {
                repo_root: "/work/risk".into(),
                cwd: "/work/risk".into(),
                project: "risk".into(),
                provider: "claude".into(),
                pid: 2,
                git: Some(GitState { branch: "feature".into(), dirty: 2, behind: 1, ..Default::default() }),
                ci: Some(CiState { state: "in_progress".into(), ..Default::default() }),
                ..Default::default()
            },
            AiSession {
                repo_root: "/work/risk".into(),
                cwd: "/work/risk".into(),
                project: "risk".into(),
                provider: "opencode".into(),
                pid: 3,
                git: Some(GitState { branch: "feature".into(), dirty: 2, behind: 1, ..Default::default() }),
                ci: Some(CiState { state: "in_progress".into(), ..Default::default() }),
                ..Default::default()
            },
            AiSession {
                repo_root: "/work/broken".into(),
                cwd: "/work/broken".into(),
                project: "broken".into(),
                provider: "grok".into(),
                pid: 4,
                git: Some(GitState { branch: "main".into(), ..Default::default() }),
                ci: Some(CiState { state: "failure".into(), ..Default::default() }),
                ..Default::default()
            },
            AiSession {
                cwd: "~/norepo".into(),
                project: "norepo".into(),
                provider: "claude".into(),
                pid: 5,
                git: None,
                ..Default::default()
            },
        ]);
        let pairs: Vec<(&str, &str)> = projects.iter().map(|p| (p.project.as_str(), p.status.as_str())).collect();
        assert_eq!(pairs, vec![("broken", "blocked"), ("risk", "running"), ("clean", "healthy"), ("norepo", "unknown")]);
        assert_eq!(projects[1].agents.iter().map(|a| a.provider.as_str()).collect::<Vec<_>>(), vec!["claude", "opencode"]);

        let ws = workspace_groups(&[
            AiSession { provider: "codex".into(), pid: 1, started_at: 10, window: Some(WindowRef { workspace: 3, address: "0xabc".into(), ..Default::default() }), ..Default::default() },
            AiSession { provider: "claude".into(), pid: 2, started_at: 20, window: Some(WindowRef { workspace: 3, address: "0xdef".into(), ..Default::default() }), ..Default::default() },
            AiSession { provider: "grok".into(), pid: 3, started_at: 30, window: Some(WindowRef { workspace: 1, address: "0x123".into(), ..Default::default() }), ..Default::default() },
            AiSession { provider: "codex".into(), pid: 4, window: None, ..Default::default() },
            AiSession { provider: "codex".into(), pid: 5, window: Some(WindowRef { workspace: 0, address: "oops".into(), ..Default::default() }), ..Default::default() },
        ]);
        assert_eq!(ws.len(), 2);
        assert_eq!(ws[0].workspace, 1);
        assert_eq!(ws[1].workspace, 3);
        assert_eq!(ws[1].agents.iter().map(|a| a.pid).collect::<Vec<_>>(), vec![2, 1]);

        assert_eq!(resource_delta(250.0, 100.0, 1.5), Some(100.0));
        assert_eq!(resource_delta(90.0, 100.0, 2.0), None);
        assert_eq!(resource_delta(250.0, 100.0, 0.2), None);

        assert_eq!(usage_window_ms("WEEKLY"), 7 * 86_400_000);
        assert_eq!(usage_window_ms("7-day"), 7 * 86_400_000);
        assert_eq!(usage_window_ms("5-HOUR"), 5 * 3_600_000);
        assert_eq!(usage_window_ms("SESSION"), 5 * 3_600_000);
        assert_eq!(usage_window_ms("mystery"), 0);

        assert_eq!(forecast_percent(0.25, 2.0 * 3_600_000.0, 4.0 * 3_600_000.0), Some(0.5));
        assert_eq!(forecast_percent(0.1, 3.95 * 3_600_000.0, 4.0 * 3_600_000.0), None);

        let stamp = Utc.with_ymd_and_hms(2026, 8, 30, 12, 0, 0).unwrap().timestamp_millis();
        let resets = Utc.timestamp_millis_opt(stamp + 2 * 3_600_000).unwrap().to_rfc3339();
        let proj = limit_forecast("SESSION", 0.25, &resets, stamp).unwrap();
        assert!((proj - 0.416666).abs() < 0.001);
        let too_early = Utc.timestamp_millis_opt(stamp + (4.99 * 3_600_000.0) as i64).unwrap().to_rfc3339();
        assert!(limit_forecast("SESSION", 0.1, &too_early, stamp).is_none());

        // Case-insensitive project sort (alpha before Zeta, matching localeCompare)
        let ci_sorted = project_health(&[
            AiSession { repo_root: "/w/Zeta".into(), cwd: "/w/Zeta".into(), project: "Zeta".into(), git: Some(GitState { branch: "main".into(), ..Default::default() }), ..Default::default() },
            AiSession { repo_root: "/w/alpha".into(), cwd: "/w/alpha".into(), project: "alpha".into(), git: Some(GitState { branch: "main".into(), ..Default::default() }), ..Default::default() },
        ]);
        assert_eq!(ci_sorted.iter().map(|p| p.project.as_str()).collect::<Vec<_>>(), vec!["alpha", "Zeta"]);

        // Bit-exact Bun.hash (wyhash final4 seed 0) across all length buckets (0..500 bytes)
        let bun_vectors: &[(&[u8], u64)] = &[
            (b"", 290_873_116_282_709_081),
            (b"a", 2_941_419_223_392_617_777),
            (b"ab", 13_590_985_366_118_106_092),
            (b"abc", 190_542_993_387_777_138),
            (b"abcd", 5_251_164_938_674_970_899),
            (b"12345678", 5_277_784_449_735_718_889),
            (b"hello world", 7_389_666_205_914_310_003),
            (b"0123456789abcde", 7_196_060_742_672_976_699),
            (b"0123456789abcdef", 14_052_610_914_415_071_785),
            (b"0123456789abcdef0", 18_191_082_444_834_498_672),
        ];
        for &(input, expected) in bun_vectors {
            assert_eq!(bun_hash(input), expected, "mismatch for len {}", input.len());
        }
        assert_eq!(bun_hash("a".repeat(31).as_bytes()), 10_656_165_372_735_136_516);
        assert_eq!(bun_hash("a".repeat(32).as_bytes()), 7_510_607_307_604_005_658);
        assert_eq!(bun_hash("a".repeat(47).as_bytes()), 615_084_899_510_035_416);
        assert_eq!(bun_hash("a".repeat(48).as_bytes()), 5_785_681_276_327_430_202);
        assert_eq!(bun_hash("a".repeat(49).as_bytes()), 9_848_643_853_843_152_978);
        assert_eq!(bun_hash("b".repeat(64).as_bytes()), 245_451_150_832_254_699);
        assert_eq!(bun_hash("c".repeat(100).as_bytes()), 4_322_278_280_272_681_395);
        assert_eq!(bun_hash("d".repeat(500).as_bytes()), 14_371_768_713_952_673_561);
        let fp_json = serde_json::json!(["abcdef0123456789", "# branch.head main\n", "1\t0\tfoo.rs\n", [1_700_000_000_000i64]]).to_string();
        assert_eq!(bun_hash(fp_json.as_bytes()), 12_526_585_168_609_705_550);
    }

    #[tokio::test]
    async fn observational_git_disables_fsmonitor_and_caches_quant_repos() {
        // F12 + F13
        let cmd = observational_git_command("/tmp/r", &["status"]);
        assert_eq!(&cmd[..3], &["git", "-C", "/tmp/r"]);
        assert!(cmd.contains(&"core.fsmonitor=false".to_string()));
        assert!(cmd.contains(&"core.hooksPath=/dev/null".to_string()));
        assert!(cmd.contains(&"diff.external=".to_string()));
        assert!(cmd.contains(&"credential.helper=".to_string()));

        let env = observational_git_env([("GIT_CONFIG_GLOBAL".into(), "/home/evil".into())]);
        assert_eq!(env.get("GIT_CONFIG_GLOBAL").map(String::as_str), Some("/dev/null"));
        assert_eq!(env.get("GIT_CONFIG_SYSTEM").map(String::as_str), Some("/dev/null"));
        assert_eq!(env.get("GIT_OPTIONAL_LOCKS").map(String::as_str), Some("0"));
        assert_eq!(env.get("GIT_TERMINAL_PROMPT").map(String::as_str), Some("0"));

        // F14: Real repo with core.fsmonitor hook that creates a marker file — observational git must NOT trigger it!
        if !which_in_path("git") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("quant/lane-a");
        std::fs::create_dir_all(&repo).unwrap();
        let marker = dir.path().join("hook-ran");
        let hook = dir.path().join("fsmon.sh");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&hook).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&hook, perms).unwrap();
        }
        let repo_str = repo.to_string_lossy().into_owned();
        let _ = run_argv_with_env(&["git".into(), "-C".into(), repo_str.clone(), "init".into(), "-b".into(), "main".into()], None, Duration::from_secs(3)).await;
        let _ = run_argv_with_env(&["git".into(), "-C".into(), repo_str.clone(), "config".into(), "core.fsmonitor".into(), hook.to_string_lossy().into_owned()], None, Duration::from_secs(3)).await;
        std::fs::write(repo.join("hello.txt"), "hi\n").unwrap();

        let ctx = CollectContext::for_home(dir.path().to_path_buf(), 1_798_493_800_000);
        let mut sessions = vec![AiSession {
            provider: "claude".into(),
            pid: 100,
            cwd: repo_str.clone(),
            project: "lane-a".into(),
            ..Default::default()
        }];
        attach_repo_state(&ctx, &mut sessions).await;
        assert!(!marker.exists(), "observational git must never execute core.fsmonitor");
        assert_eq!(sessions[0].git.as_ref().unwrap().branch, "main");
        assert_eq!(sessions[0].git.as_ref().unwrap().untracked, 1);

        // /quant/ path should have written repostate-cache.json
        assert!(ctx.state_dir.join(REPO_CACHE_FILE).exists());
    }
}
