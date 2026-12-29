//! GITHUB · LAST 7 DAYS (`github-activity.ts`): `gh api` events + commits
//! walk/backfill/reconcile, store `github-activity.json` (0600), backoff
//! `min(5m, 1m·2^min(fail,8))`, `INFOMARCHY_SKIP_GITHUB`.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::future::Future;
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use indexmap::IndexMap;
use infomarchy_core::heatmap::{ForgeCell, ForgeHeatmap, WeekCount, HEATMAP_CELLS};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::context::CollectContext;
use crate::data::heatmap::activity_cell_index;

pub const GITHUB_REFRESH_MS: i64 = 5 * 60_000;
pub const GITHUB_BACKFILL_MS: i64 = 60_000;
pub const GITHUB_RECONCILE_MS: i64 = 6 * 3_600_000;
pub const GITHUB_LOGIN_TTL_MS: i64 = 24 * 3_600_000;
pub const GITHUB_WINDOW_MS: i64 = 7 * 86_400_000 + 3_600_000;
pub const GITHUB_FORWARD_OVERLAP_MS: i64 = 48 * 3_600_000;
pub const GITHUB_COMMAND_TIMEOUT_MS: u64 = 4000;
pub const GITHUB_PAGE_SIZE: usize = 100;
pub const GITHUB_PAGES_PER_FETCH: usize = 2;
pub const GITHUB_SEARCH_MAX_PAGES: u32 = 10;
pub const GITHUB_EVENT_MAX_PAGES: u32 = 3;
pub const GITHUB_STALE_AFTER_MS: i64 = 15 * 60_000;
pub const GITHUB_STORE_MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_STORE_ROWS: usize = 6000;
const MAX_REPO_NAME: usize = 140;
const MAX_CMD_STDOUT: usize = 1024 * 1024;
const KILL_GRACE_MS: u64 = 250;

pub const GITHUB_KINDS: &[&str] = &["commit", "pr", "review", "issue", "comment", "other"];

static RE_LOGIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$").unwrap());
static RE_REPO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z0-9](?:[A-Za-z0-9-]{0,38}))/([A-Za-z0-9_.-]{1,100})$").unwrap());
static RE_EVENT_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{1,24}$").unwrap());
static RE_SHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{7,64}$").unwrap());
static RE_GIT_SSH_GITHUB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^git@github\.com:").unwrap());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubWalk {
    pub from: i64,
    pub to: i64,
    pub end: i64,
    pub page: u32,
    pub fetched: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubStore {
    pub login: String,
    pub login_checked_at: i64,
    pub attempted_at: i64,
    pub fetched_at: i64,
    pub ok_at: i64,
    pub commits_at: i64,
    pub reconciled_at: i64,
    pub fail_count: u32,
    pub covered_from: i64,
    pub forward: Option<GithubWalk>,
    pub backfill: Option<GithubWalk>,
    pub newest_event_id: String,
    pub commits: IndexMap<String, (i64, String)>,
    pub events: IndexMap<String, (i64, String, String)>,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubEventItem {
    pub id: String,
    pub ts: i64,
    pub kind: String,
    pub repo: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubCommitItem {
    pub sha: String,
    pub ts: i64,
    pub repo: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubCommitPage {
    pub total: u64,
    pub incomplete: bool,
    pub items: Vec<GithubCommitItem>,
}

pub fn empty_github_store() -> GithubStore {
    GithubStore::default()
}

pub fn github_fetch_enabled(skip_env: Option<&str>) -> bool {
    skip_env != Some("1")
}

pub fn valid_github_login(value: &str) -> String {
    let login = value.trim();
    if RE_LOGIN.is_match(login) { login.to_owned() } else { String::new() }
}

pub fn valid_repo(value: &str) -> String {
    let repo = value.trim();
    if repo.len() > MAX_REPO_NAME {
        return String::new();
    }
    if let Some(caps) = RE_REPO.captures(repo) {
        let name = &caps[2];
        if name != "." && name != ".." {
            return repo.to_owned();
        }
    }
    String::new()
}

/// Resolve a git remote URL to GitHub `owner/name` (only `github.com`).
/// Credentials / userinfo are stripped and never returned.
pub fn github_repo_from_remote(value: &str) -> String {
    let raw = value.trim();
    if raw.is_empty() || raw.len() > 512 || raw.bytes().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
        return String::new();
    }
    let path = if RE_GIT_SSH_GITHUB.is_match(raw) {
        raw.split_once(':').map(|(_, rest)| rest).unwrap_or("").to_owned()
    } else {
        let Ok(url) = reqwest::Url::parse(raw) else { return String::new() };
        if !url.host_str().is_some_and(|h| h.eq_ignore_ascii_case("github.com")) {
            return String::new();
        }
        if !matches!(url.scheme(), "https" | "http" | "ssh") {
            return String::new();
        }
        if !matches!(url.port(), None | Some(443) | Some(22)) {
            return String::new();
        }
        url.path().to_owned()
    };
    let trimmed = strip_git_suffix(&path).trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 2 {
        return String::new();
    }
    valid_repo(&format!("{}/{}", parts[0], parts[1]))
}

fn strip_git_suffix(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".git") {
        s.get(..bytes.len() - 4).unwrap_or(s)
    } else {
        s
    }
}

fn valid_event_id_str(s: &str) -> String {
    if RE_EVENT_ID.is_match(s) { s.to_owned() } else { String::new() }
}

fn valid_event_id_val(v: Option<&serde_json::Value>) -> String {
    match v {
        Some(serde_json::Value::String(s)) => valid_event_id_str(s),
        Some(serde_json::Value::Number(n)) => {
            if let Some(u) = n.as_u64() {
                valid_event_id_str(&u.to_string())
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f >= 0.0 && f.fract() == 0.0 {
                    valid_event_id_str(&(f as u64).to_string())
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

/// Compare decimal event ids numerically without losing precision past `2^53`.
pub fn compare_event_ids(a: &str, b: &str) -> Ordering {
    fn strip(s: &str) -> &str {
        let t = s.trim_start_matches('0');
        if t.is_empty() && !s.is_empty() { "0" } else { t }
    }
    let left = strip(a);
    let right = strip(b);
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

fn stamp_of(v: Option<&serde_json::Value>) -> i64 {
    match v {
        Some(serde_json::Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                if i > 0 { i } else { 0 }
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f > 0.0 { f.floor() as i64 } else { 0 }
            } else {
                0
            }
        }
        Some(serde_json::Value::String(s)) if !s.is_empty() => DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.timestamp_millis())
            .filter(|&ms| ms > 0)
            .unwrap_or(0),
        _ => 0,
    }
}

fn finite_pos_i64(v: Option<&serde_json::Value>) -> i64 {
    match v {
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
            .filter(|&x| x > 0)
            .unwrap_or(0),
        Some(serde_json::Value::String(s)) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite() && *f > 0.0)
            .map(|f| f as i64)
            .unwrap_or(0),
        Some(serde_json::Value::Bool(true)) => 1,
        _ => 0,
    }
}

fn normalize_walk(raw: Option<&serde_json::Value>) -> Option<GithubWalk> {
    let obj = raw?.as_object()?;
    let from = finite_pos_i64(obj.get("from"));
    let to = finite_pos_i64(obj.get("to"));
    let end = to.max(finite_pos_i64(obj.get("end")));
    let page = finite_pos_i64(obj.get("page"));
    let fetched = finite_pos_i64(obj.get("fetched")).max(0) as u32;
    if from > 0 && to > 0 && to > from && (1..=GITHUB_SEARCH_MAX_PAGES as i64).contains(&page) {
        Some(GithubWalk { from, to, end, page: page as u32, fetched })
    } else {
        None
    }
}

pub fn normalize_github_store(raw: &serde_json::Value) -> GithubStore {
    let mut store = empty_github_store();
    let Some(source) = raw.as_object() else { return store };
    store.login = source.get("login").and_then(|v| v.as_str()).map(valid_github_login).unwrap_or_default();
    store.login_checked_at = finite_pos_i64(source.get("loginCheckedAt"));
    store.attempted_at = finite_pos_i64(source.get("attemptedAt"));
    store.fetched_at = finite_pos_i64(source.get("fetchedAt"));
    store.ok_at = finite_pos_i64(source.get("okAt"));
    store.commits_at = finite_pos_i64(source.get("commitsAt"));
    store.reconciled_at = finite_pos_i64(source.get("reconciledAt"));
    store.fail_count = (finite_pos_i64(source.get("failCount")) as u32).min(16);
    store.covered_from = finite_pos_i64(source.get("coveredFrom"));
    store.newest_event_id = valid_event_id_val(source.get("newestEventId"));
    store.error = source
        .get("error")
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(120).collect())
        .unwrap_or_default();
    store.forward = normalize_walk(source.get("forward"));
    store.backfill = normalize_walk(source.get("backfill"));

    if let Some(commits) = source.get("commits").and_then(|v| v.as_object()) {
        for (sha, row) in commits.iter().take(MAX_STORE_ROWS) {
            if !RE_SHA.is_match(sha) {
                continue;
            }
            let Some(arr) = row.as_array() else { continue };
            let ts = finite_pos_i64(arr.first());
            let repo = arr.get(1).and_then(|v| v.as_str()).map(valid_repo).unwrap_or_default();
            if ts > 0 && !repo.is_empty() {
                store.commits.insert(sha.clone(), (ts, repo));
            }
        }
    }

    if let Some(events) = source.get("events").and_then(|v| v.as_object()) {
        for (id, row) in events.iter().take(MAX_STORE_ROWS) {
            if valid_event_id_str(id).is_empty() {
                continue;
            }
            let Some(arr) = row.as_array() else { continue };
            let ts = finite_pos_i64(arr.first());
            let kind = arr.get(1).and_then(|v| v.as_str()).unwrap_or("");
            let repo = arr.get(2).and_then(|v| v.as_str()).map(valid_repo).unwrap_or_default();
            if ts > 0 && !repo.is_empty() && GITHUB_KINDS.contains(&kind) && kind != "commit" {
                store.events.insert(id.clone(), (ts, kind.to_owned(), repo));
            }
        }
    }

    store
}

/// Plain JSON parse under the 4 MiB store cap (never uses the 2048-entry
/// generic bounded reader, so a week of >2048 commits survives round-trip).
pub fn parse_github_store_text(text: Option<&str>) -> GithubStore {
    let Some(text) = text else { return empty_github_store() };
    if text.is_empty() || text.len() > GITHUB_STORE_MAX_BYTES {
        return empty_github_store();
    }
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(val) => normalize_github_store(&val),
        Err(_) => empty_github_store(),
    }
}

pub fn github_event_kind(event_type: Option<&str>) -> &'static str {
    match event_type.unwrap_or("") {
        "PushEvent" => "",
        "PullRequestEvent" => "pr",
        "PullRequestReviewEvent" | "PullRequestReviewCommentEvent" | "PullRequestReviewThreadEvent" => "review",
        "IssuesEvent" => "issue",
        "IssueCommentEvent" | "CommitCommentEvent" | "DiscussionCommentEvent" => "comment",
        "CreateEvent"
        | "DeleteEvent"
        | "ForkEvent"
        | "GollumEvent"
        | "MemberEvent"
        | "PublicEvent"
        | "ReleaseEvent"
        | "SponsorshipEvent"
        | "WatchEvent"
        | "DiscussionEvent" => "other",
        _ => "",
    }
}

pub fn github_kind_label(kind: &str) -> &str {
    match kind {
        "commit" => "commits",
        "pr" => "PRs",
        "review" => "reviews",
        "issue" => "issues",
        "comment" => "comments",
        "other" => "other",
        _ => kind,
    }
}

pub fn parse_github_events(text: &str) -> Option<Vec<GithubEventItem>> {
    let val: serde_json::Value = serde_json::from_str(text).ok()?;
    let rows = val.as_array()?;
    let mut result = Vec::new();
    for row in rows.iter().take(1000) {
        let Some(entry) = row.as_object() else { continue };
        let id = valid_event_id_val(entry.get("id"));
        let ts = stamp_of(entry.get("ts"));
        let repo = entry.get("repo").and_then(|v| v.as_str()).map(valid_repo).unwrap_or_default();
        if id.is_empty() || ts <= 0 || repo.is_empty() {
            continue;
        }
        let kind = github_event_kind(entry.get("type").and_then(|v| v.as_str())).to_owned();
        result.push(GithubEventItem { id, ts, kind, repo });
    }
    Some(result)
}

pub fn parse_github_commits(text: &str) -> Option<GithubCommitPage> {
    let val: serde_json::Value = serde_json::from_str(text).ok()?;
    let source = val.as_object()?;
    let total_f = match source.get("total") {
        Some(serde_json::Value::Number(n)) => n.as_f64()?,
        Some(serde_json::Value::String(s)) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    if !total_f.is_finite() || total_f < 0.0 {
        return None;
    }
    let raw_items = source.get("items")?.as_array()?;
    let mut items = Vec::new();
    for row in raw_items.iter().take(1000) {
        let Some(entry) = row.as_object() else { continue };
        let sha = entry.get("sha").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
        let ts = stamp_of(entry.get("ts"));
        let repo = entry.get("repo").and_then(|v| v.as_str()).map(valid_repo).unwrap_or_default();
        if !RE_SHA.is_match(&sha) || ts <= 0 || repo.is_empty() {
            continue;
        }
        items.push(GithubCommitItem { sha, ts, repo });
    }
    Some(GithubCommitPage {
        total: total_f.floor() as u64,
        incomplete: source.get("incomplete").and_then(|v| v.as_bool()) == Some(true),
        items,
    })
}

pub fn github_window_start(now: i64) -> i64 {
    now - GITHUB_WINDOW_MS
}

pub fn github_coverage_complete(store: &GithubStore, now: i64) -> bool {
    store.commits_at > 0 && store.covered_from > 0 && store.covered_from <= github_window_start(now)
}

pub fn github_refresh_interval(store: &GithubStore, now: i64) -> i64 {
    if !store.error.is_empty() {
        let shift = store.fail_count.min(8);
        let backoff = GITHUB_BACKFILL_MS.saturating_mul(1i64 << shift);
        return GITHUB_REFRESH_MS.min(backoff);
    }
    if store.forward.is_none() && store.backfill.is_none() && github_coverage_complete(store, now) {
        GITHUB_REFRESH_MS
    } else {
        GITHUB_BACKFILL_MS
    }
}

pub fn github_refresh_due(store: &GithubStore, now: i64) -> bool {
    let last = store.attempted_at.max(store.fetched_at);
    if last <= 0 || last > now {
        return true;
    }
    now - last >= github_refresh_interval(store, now)
}

pub fn prune_github_store(store: &mut GithubStore, now: i64) {
    let floor = github_window_start(now);
    let ceiling = now + 3_600_000;
    store.commits.retain(|_, (ts, _)| *ts >= floor && *ts <= ceiling);
    store.events.retain(|_, (ts, _, _)| *ts >= floor && *ts <= ceiling);
    if store.covered_from > 0 && store.covered_from < floor {
        store.covered_from = floor;
    }
    if store.backfill.as_ref().is_some_and(|w| w.to <= floor) {
        store.backfill = None;
    }
    if store.forward.as_ref().is_some_and(|w| w.to <= floor) {
        store.forward = None;
    }
}

pub fn iso_stamp(ts_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ts_ms)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".into())
}

pub fn github_search_query(login: &str, from: i64, to: i64) -> String {
    format!("author:{login} author-date:{}..{}", iso_stamp(from), iso_stamp(to))
}

struct CommitFetch {
    items: Vec<GithubCommitItem>,
    total: u64,
    received: u32,
    pages_read: u32,
    ended: bool,
    reliable: bool,
}

async fn fetch_commit_range<F, Fut>(
    run: &F,
    login: &str,
    from: i64,
    to: i64,
    first_page: u32,
    pages: usize,
) -> Option<CommitFetch>
where
    F: Fn(Vec<String>, Duration) -> Fut,
    Fut: Future<Output = String>,
{
    if to <= from {
        return Some(CommitFetch {
            items: Vec::new(),
            total: 0,
            received: 0,
            pages_read: 0,
            ended: true,
            reliable: true,
        });
    }
    let query = github_search_query(login, from, to);
    let timeout = Duration::from_millis(GITHUB_COMMAND_TIMEOUT_MS);
    let futs: Vec<_> = (0..pages)
        .map(|idx| {
            let argv = vec![
                "gh".into(),
                "api".into(),
                "-X".into(),
                "GET".into(),
                "search/commits".into(),
                "-f".into(),
                format!("q={query}"),
                "-F".into(),
                format!("per_page={GITHUB_PAGE_SIZE}"),
                "-F".into(),
                format!("page={}", first_page + idx as u32),
                "-F".into(),
                "sort=author-date".into(),
                "-F".into(),
                "order=desc".into(),
                "--jq".into(),
                "{total: .total_count, incomplete: .incomplete_results, items: [.items[] | {sha, ts: .commit.author.date, repo: .repository.full_name}]}".into(),
            ];
            run(argv, timeout)
        })
        .collect();
    let outputs = futures::future::join_all(futs).await;

    let first = parse_github_commits(&outputs[0])?;
    let mut result = CommitFetch {
        items: first.items.clone(),
        total: first.total,
        received: 0,
        pages_read: 0,
        ended: false,
        reliable: !first.incomplete,
    };
    if first.incomplete {
        return Some(result);
    }
    result.received = first.items.len() as u32;
    result.pages_read = 1;
    result.ended = first.items.len() < GITHUB_PAGE_SIZE;

    for out in outputs.iter().skip(1) {
        if result.ended {
            break;
        }
        let Some(page) = parse_github_commits(out) else {
            result.reliable = false;
            break;
        };
        result.items.extend(page.items.iter().cloned());
        if page.incomplete {
            result.reliable = false;
            break;
        }
        result.received += page.items.len() as u32;
        result.pages_read += 1;
        result.ended = page.items.len() < GITHUB_PAGE_SIZE;
    }
    Some(result)
}

struct EventFetch {
    rows: Vec<GithubEventItem>,
    failed: bool,
    newest_id: String,
}

async fn fetch_events<F, Fut>(run: &F, login: &str, newest_known_id: &str, max_pages: u32) -> EventFetch
where
    F: Fn(Vec<String>, Duration) -> Fut,
    Fut: Future<Output = String>,
{
    let mut result = EventFetch { rows: Vec::new(), failed: false, newest_id: newest_known_id.to_owned() };
    let timeout = Duration::from_millis(GITHUB_COMMAND_TIMEOUT_MS);
    for page in 1..=max_pages {
        let argv = vec![
            "gh".into(),
            "api".into(),
            "-X".into(),
            "GET".into(),
            format!("/users/{login}/events"),
            "-F".into(),
            format!("per_page={GITHUB_PAGE_SIZE}"),
            "-F".into(),
            format!("page={page}"),
            "--jq".into(),
            "[.[] | {id, type, ts: .created_at, repo: .repo.name}]".into(),
        ];
        let output = run(argv, timeout).await;
        let Some(rows) = parse_github_events(&output) else {
            result.failed = true;
            break;
        };
        let mut reached_known = false;
        let count = rows.len();
        for row in rows {
            if !newest_known_id.is_empty() && compare_event_ids(&row.id, newest_known_id) != Ordering::Greater {
                reached_known = true;
                continue;
            }
            if result.newest_id.is_empty() || compare_event_ids(&row.id, &result.newest_id) == Ordering::Greater {
                result.newest_id = row.id.clone();
            }
            result.rows.push(row);
        }
        if reached_known || count < GITHUB_PAGE_SIZE {
            break;
        }
    }
    result
}

fn reset_github_rows(store: &mut GithubStore) {
    store.commits.clear();
    store.events.clear();
    store.covered_from = 0;
    store.forward = None;
    store.backfill = None;
    store.newest_event_id.clear();
    store.commits_at = 0;
    store.fetched_at = 0;
    store.ok_at = 0;
    store.reconciled_at = 0;
}

fn advance_walk(walk: &mut GithubWalk, fetch: &CommitFetch) -> bool {
    walk.fetched = walk.fetched.saturating_add(fetch.received);
    if fetch.reliable && (fetch.ended || u64::from(walk.fetched) >= fetch.total) {
        return true;
    }
    if fetch.pages_read == 0 {
        return false;
    }
    let next_page = walk.page + fetch.pages_read;
    if next_page <= GITHUB_SEARCH_MAX_PAGES {
        walk.page = next_page;
        return false;
    }
    let oldest = fetch.items.iter().map(|r| r.ts).min().unwrap_or(walk.to);
    walk.to = if oldest < walk.to { oldest } else { walk.to - 1000 };
    walk.page = 1;
    walk.fetched = 0;
    walk.to <= walk.from
}

/// One refresh step. Never throws; failed feeds preserve cached rows and record
/// a short reason + increment `fail_count`.
pub async fn refresh_github_activity<F, Fut>(store: &mut GithubStore, now: i64, run: F, gh_available: bool)
where
    F: Fn(Vec<String>, Duration) -> Fut,
    Fut: Future<Output = String>,
{
    store.attempted_at = now;
    let fail = |store: &mut GithubStore, msg: &str| {
        store.error = msg.to_owned();
        store.fail_count = (store.fail_count + 1).min(16);
    };
    if !gh_available {
        fail(store, "gh not installed");
        return;
    }

    if store.login.is_empty() || now - store.login_checked_at >= GITHUB_LOGIN_TTL_MS || store.login_checked_at > now {
        let out = run(
            vec!["gh".into(), "api".into(), "user".into(), "--jq".into(), ".login".into()],
            Duration::from_millis(GITHUB_COMMAND_TIMEOUT_MS),
        )
        .await;
        let login = valid_github_login(&out);
        if !login.is_empty() {
            if !store.login.is_empty() && store.login != login {
                reset_github_rows(store);
            }
            store.login = login;
            store.login_checked_at = now;
        } else if store.login.is_empty() {
            fail(store, "gh not authenticated");
            return;
        }
    }

    let window_start = github_window_start(now);
    let first_fill = store.commits_at <= 0;
    if first_fill || store.reconciled_at <= 0 {
        store.reconciled_at = now;
    } else if now - store.reconciled_at >= GITHUB_RECONCILE_MS {
        store.reconciled_at = now;
        store.covered_from = store.commits_at;
        store.backfill = None;
    }

    if store.forward.is_none() {
        let from = if first_fill { window_start } else { window_start.max(store.commits_at - GITHUB_FORWARD_OVERLAP_MS) };
        store.forward = Some(GithubWalk { from, to: now, end: now, page: 1, fetched: 0 });
    }
    if store.backfill.is_none() && !first_fill && store.covered_from > window_start {
        store.backfill = Some(GithubWalk { from: window_start, to: store.covered_from, end: store.covered_from, page: 1, fetched: 0 });
    }

    let mut forward_walk = store.forward.clone().unwrap();
    let mut backfill_walk = store.backfill.clone();
    let login = store.login.clone();
    let newest_known = store.newest_event_id.clone();

    let (events, forward, backward) = tokio::join!(
        fetch_events(&run, &login, &newest_known, GITHUB_EVENT_MAX_PAGES),
        fetch_commit_range(&run, &login, forward_walk.from, forward_walk.to, forward_walk.page, GITHUB_PAGES_PER_FETCH),
        async {
            match &backfill_walk {
                Some(bw) => fetch_commit_range(&run, &login, bw.from, bw.to, bw.page, GITHUB_PAGES_PER_FETCH).await,
                None => None,
            }
        }
    );

    let mut failures: Vec<&str> = Vec::new();

    for row in events.rows {
        if !row.kind.is_empty() {
            store.events.insert(row.id, (row.ts, row.kind, row.repo));
        }
    }
    if events.failed {
        failures.push("events");
    } else {
        store.newest_event_id = events.newest_id;
    }

    if let Some(ref fwd) = forward {
        for row in &fwd.items {
            store.commits.insert(row.sha.clone(), (row.ts, row.repo.clone()));
        }
        if advance_walk(&mut forward_walk, fwd) {
            let prev_cov = if store.covered_from > 0 { store.covered_from } else { i64::MAX };
            store.covered_from = prev_cov.min(forward_walk.from);
            store.commits_at = forward_walk.end;
            store.forward = None;
        } else {
            store.forward = Some(forward_walk);
        }
    } else {
        failures.push("commits");
    }

    if let Some(mut bw) = backfill_walk.take() {
        if let Some(ref bwd) = backward {
            for row in &bwd.items {
                store.commits.insert(row.sha.clone(), (row.ts, row.repo.clone()));
            }
            if advance_walk(&mut bw, bwd) {
                store.covered_from = store.covered_from.min(bw.from);
                store.backfill = None;
            } else {
                store.backfill = Some(bw);
            }
        } else {
            failures.push("backfill");
            store.backfill = Some(bw);
        }
    }

    if !events.failed || forward.is_some() {
        store.fetched_at = now;
    }
    if !failures.is_empty() {
        store.error = format!("{} fetch failed", failures.join("+"));
        store.fail_count = (store.fail_count + 1).min(16);
    } else {
        store.error.clear();
        store.fail_count = 0;
        store.ok_at = now;
    }
    prune_github_store(store, now);
}

pub fn github_cells(
    store: &GithubStore,
    day_starts: &[i64],
    cell_index: impl Fn(i64, &[i64]) -> i32,
) -> Vec<ForgeCell> {
    let mut cells = vec![ForgeCell::default(); HEATMAP_CELLS];
    let mut add = |ts: i64, kind: &str, repo: &str| {
        let idx = cell_index(ts, day_starts);
        if !(0..HEATMAP_CELLS as i32).contains(&idx) {
            return;
        }
        let cell = &mut cells[idx as usize];
        cell.total += 1;
        *cell.by_kind.entry(kind.to_owned()).or_insert(0) += 1;
        *cell.by_repo.entry(repo.to_owned()).or_insert(0) += 1;
    };
    for (ts, repo) in store.commits.values() {
        add(*ts, "commit", repo);
    }
    for (ts, kind, repo) in store.events.values() {
        add(*ts, kind, repo);
    }
    cells
}

pub fn github_counts(store: &GithubStore, today_start: i64, week_start: i64) -> BTreeMap<String, WeekCount> {
    let mut counts: BTreeMap<String, WeekCount> = BTreeMap::new();
    let mut bump = |ts: i64, kind: &str| {
        if ts < week_start {
            return;
        }
        let entry = counts
            .entry(kind.to_owned())
            .or_insert_with(|| WeekCount { week: 0, today: Some(0) });
        entry.week += 1;
        if ts >= today_start {
            *entry.today.get_or_insert(0) += 1;
        }
    };
    for (ts, _) in store.commits.values() {
        bump(*ts, "commit");
    }
    for (ts, kind, _) in store.events.values() {
        bump(*ts, kind);
    }
    counts
}

pub fn github_snapshot(
    store: &GithubStore,
    now: i64,
    day_starts: &[i64],
    cell_index: impl Fn(i64, &[i64]) -> i32,
    gh_available: bool,
) -> ForgeHeatmap {
    let today_start = day_starts.get(6).copied().unwrap_or(now);
    let week_start = day_starts.first().copied().unwrap_or_else(|| github_window_start(now));
    let has_data = !store.commits.is_empty() || !store.events.is_empty();
    let state = if !gh_available {
        "missing"
    } else if store.login.is_empty() {
        "unauthenticated"
    } else if store.fetched_at <= 0 {
        if !store.error.is_empty() && !has_data { "unavailable" } else { "pending" }
    } else if !store.error.is_empty()
        && !(store.ok_at > 0 && now >= store.ok_at && now - store.ok_at < GITHUB_STALE_AFTER_MS)
    {
        if has_data { "stale" } else { "unavailable" }
    } else {
        "ok"
    };

    ForgeHeatmap {
        state: state.into(),
        login: store.login.clone(),
        fetched_at: store.fetched_at,
        coverage: if github_coverage_complete(store, now) { "complete" } else { "partial" }.into(),
        covered_from: store.covered_from,
        error: store.error.clone(),
        days: day_starts.to_vec(),
        cells: github_cells(store, day_starts, cell_index),
        counts: github_counts(store, today_start, week_start),
    }
}

/// Collector entry point: single-writer (`ctx.instance != "overlay"`),
/// `github-activity.json` (0600 atomic, O_NOFOLLOW), respects `INFOMARCHY_SKIP_GITHUB`.
pub async fn collect_github(ctx: &CollectContext, days: &[i64]) -> ForgeHeatmap {
    let gh_available = which_in_path("gh");
    let store_path = ctx.state_dir.join("github-activity.json");
    let existing_text = read_regular_nofollow(&store_path, 8 * 1024 * 1024);
    let mut store = parse_github_store_text(existing_text.as_deref());
    let writer = ctx.instance != "overlay";
    let enabled = !ctx.env.skip_github;

    if writer && gh_available && enabled && github_refresh_due(&store, ctx.now) {
        refresh_github_activity(&mut store, ctx.now, run_gh_cmd, gh_available).await;
        if let Ok(json) = serde_json::to_string(&store) {
            let _ = crate::util::write_private_state_file(&ctx.state_dir, "github-activity.json", &json);
        }
    }

    github_snapshot(&store, ctx.now, days, activity_cell_index, gh_available)
}

pub(crate) fn which_in_path(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else { return false };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if let Ok(meta) = std::fs::metadata(&candidate)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111) != 0
        {
            return true;
        }
    }
    false
}

async fn run_gh_cmd(argv: Vec<String>, timeout: Duration) -> String {
    let Some((prog, args)) = argv.split_first() else { return String::new() };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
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

fn read_regular_nofollow(path: &Path, limit: u64) -> Option<String> {
    let flags = nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits();
    let file = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut buf = Vec::with_capacity(meta.len().min(limit) as usize);
    file.take(limit + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > limit {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use chrono::{Local, TimeZone};
    use crate::data::heatmap::{activity_cell_index, day_starts};

    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 86_400_000;
    const MINUTE: i64 = 60_000;

    fn test_now() -> i64 {
        Local.with_ymd_and_hms(2026, 9, 5, 21, 0, 0).earliest().unwrap().timestamp_millis()
    }

    fn sha(i: usize) -> String {
        format!("{i:07x}")
    }

    fn commits_json(items: &[(&str, i64, &str)], total: usize, incomplete: bool) -> String {
        let rows: Vec<serde_json::Value> = items
            .iter()
            .map(|(s, ts, repo)| serde_json::json!({ "sha": s, "ts": iso_stamp(*ts), "repo": repo }))
            .collect();
        serde_json::json!({ "total": total, "incomplete": incomplete, "items": rows }).to_string()
    }

    fn events_json(items: &[(&str, &str, i64, &str)]) -> String {
        let rows: Vec<serde_json::Value> = items
            .iter()
            .map(|(id, ty, ts, repo)| serde_json::json!({ "id": id, "type": ty, "ts": iso_stamp(*ts), "repo": repo }))
            .collect();
        serde_json::Value::Array(rows).to_string()
    }

    fn ready_store(now: i64) -> GithubStore {
        GithubStore {
            login: "nixfred".into(),
            login_checked_at: now - HOUR,
            attempted_at: now - GITHUB_REFRESH_MS,
            fetched_at: now - GITHUB_REFRESH_MS,
            ok_at: now - GITHUB_REFRESH_MS,
            commits_at: now - GITHUB_REFRESH_MS,
            reconciled_at: now - HOUR,
            covered_from: now - GITHUB_WINDOW_MS,
            ..Default::default()
        }
    }

    fn parse_cmd_arg(cmd: &[String], flag: &str, prefix: &str) -> String {
        cmd.windows(2)
            .find(|w| w[0] == flag && w[1].starts_with(prefix))
            .map(|w| w[1][prefix.len()..].to_owned())
            .unwrap_or_default()
    }

    fn parse_range(cmd: &[String]) -> (String, String) {
        let q = parse_cmd_arg(cmd, "-f", "q=");
        if let Some(pos) = q.find("author-date:") {
            let rest = &q[pos + "author-date:".len()..];
            let token = rest.split_whitespace().next().unwrap_or("");
            if let Some((f, t)) = token.split_once("..") {
                return (f.to_owned(), t.to_owned());
            }
        }
        (String::new(), String::new())
    }

    #[test]
    fn classification_validation_and_event_id_comparison() {
        assert_eq!(github_event_kind(Some("PushEvent")), "");
        assert_eq!(github_event_kind(Some("PullRequestEvent")), "pr");
        assert_eq!(github_event_kind(Some("PullRequestReviewEvent")), "review");
        assert_eq!(github_event_kind(Some("IssuesEvent")), "issue");
        assert_eq!(github_event_kind(Some("IssueCommentEvent")), "comment");
        assert_eq!(github_event_kind(Some("WatchEvent")), "other");
        assert_eq!(github_event_kind(Some("MysteryEvent")), "");
        assert_eq!(github_event_kind(None), "");
        assert_eq!(github_kind_label("pr"), "PRs");

        assert_eq!(valid_github_login(" nixfred\n"), "nixfred");
        assert_eq!(valid_github_login("-bad"), "");
        assert_eq!(valid_github_login(&"a".repeat(40)), "");

        assert_eq!(compare_event_ids("9", "10"), Ordering::Less);
        assert_eq!(compare_event_ids("20194097375", "20193987829"), Ordering::Greater);
        assert_eq!(compare_event_ids("99999999999999999999", "100000000000000000000"), Ordering::Less);
        assert_eq!(compare_event_ids("007", "7"), Ordering::Equal);
    }

    #[test]
    fn feed_parsing_and_search_query() {
        let now = test_now();
        let rows = parse_github_events(&events_json(&[
            ("1", "PullRequestEvent", now - HOUR, "nixfred/infomarchy"),
            ("2", "PushEvent", now - HOUR, "nixfred/infomarchy"),
            ("x", "IssuesEvent", now - HOUR, "nixfred/infomarchy"),
            ("3", "IssuesEvent", now - HOUR, "not a repo"),
        ]))
        .unwrap();
        assert_eq!(
            rows,
            vec![
                GithubEventItem { id: "1".into(), ts: now - HOUR, kind: "pr".into(), repo: "nixfred/infomarchy".into() },
                GithubEventItem { id: "2".into(), ts: now - HOUR, kind: "".into(), repo: "nixfred/infomarchy".into() },
            ]
        );
        assert!(parse_github_events("not json").is_none());
        assert!(parse_github_events("{}").is_none());
        assert_eq!(parse_github_events("[]").unwrap(), vec![]);

        let parsed = parse_github_commits(&commits_json(
            &[("abc1234", now - 2 * HOUR, "nixfred/blip"), ("ZZZ", now, "nixfred/blip")],
            155,
            true,
        ))
        .unwrap();
        assert_eq!(parsed.total, 155);
        assert!(parsed.incomplete);
        assert_eq!(
            parsed.items,
            vec![GithubCommitItem { sha: "abc1234".into(), ts: now - 2 * HOUR, repo: "nixfred/blip".into() }]
        );
        assert!(!parse_github_commits(&commits_json(&[], 0, false)).unwrap().incomplete);
        assert!(parse_github_commits("").is_none());
        assert!(parse_github_commits("[]").is_none());
        assert!(parse_github_commits(r#"{"total":"many","items":[]}"#).is_none());

        let from = Utc.with_ymd_and_hms(2026, 8, 29, 0, 0, 0).unwrap().timestamp_millis();
        let to = Utc.with_ymd_and_hms(2026, 9, 4, 3, 48, 41).unwrap().timestamp_millis();
        assert_eq!(
            github_search_query("nixfred", from, to),
            "author:nixfred author-date:2026-08-29T00:00:00Z..2026-09-04T03:48:41Z"
        );
    }

    #[test]
    fn store_normalization_2600_roundtrip_prune_and_cadence() {
        let now = test_now();
        let store = normalize_github_store(&serde_json::json!({
            "login": "nixfred", "loginCheckedAt": now, "fetchedAt": now, "coveredFrom": now - DAY,
            "failCount": 99, "newestEventId": "12ab",
            "backfill": { "from": now - DAY, "to": now - 2 * DAY, "page": 1, "fetched": 0 },
            "commits": { "abc1234": [now - HOUR, "nixfred/blip"], "bad": [now, "nixfred/blip"], "def5678": ["soon", "nixfred/blip"] },
            "events": { "1": [now - HOUR, "pr", "nixfred/blip"], "2": [now - HOUR, "commit", "nixfred/blip"], "3": [now - HOUR, "pr", "../etc"] },
            "error": 7
        }));
        assert_eq!(store.commits.keys().cloned().collect::<Vec<_>>(), vec!["abc1234"]);
        assert_eq!(store.events.keys().cloned().collect::<Vec<_>>(), vec!["1"]);
        assert_eq!(store.error, "");
        assert_eq!(store.fail_count, 16);
        assert_eq!(store.newest_event_id, "");
        assert!(store.backfill.is_none());

        let w = normalize_github_store(&serde_json::json!({
            "backfill": { "from": now - 3 * DAY, "to": now - DAY, "page": 4, "fetched": 300 }
        }))
        .backfill
        .unwrap();
        assert_eq!(w, GithubWalk { from: now - 3 * DAY, to: now - DAY, end: now - DAY, page: 4, fetched: 300 });
        assert_eq!(normalize_github_store(&serde_json::Value::Null), empty_github_store());
        assert_eq!(normalize_github_store(&serde_json::json!([])), empty_github_store());

        // 2600 commits survive plain disk round-trip
        let mut big = ready_store(now);
        for i in 0..2600 {
            big.commits.insert(sha(i), (now - i as i64 * MINUTE, "nixfred/blip".into()));
        }
        let text = serde_json::to_string(&big).unwrap();
        let back = parse_github_store_text(Some(&text));
        assert_eq!(back.commits.len(), 2600);
        assert_eq!(back.covered_from, big.covered_from);
        assert_eq!(parse_github_store_text(Some("")), empty_github_store());
        assert_eq!(parse_github_store_text(Some("{not json")), empty_github_store());
        assert_eq!(parse_github_store_text(None), empty_github_store());

        // Prune
        let mut p = empty_github_store();
        p.commits.insert("old0000".into(), (now - GITHUB_WINDOW_MS - 1, "a/b".into()));
        p.commits.insert("kept000".into(), (now - GITHUB_WINDOW_MS + 1, "a/b".into()));
        p.commits.insert("future0".into(), (now + 2 * HOUR, "a/b".into()));
        p.events.insert("9".into(), (now - 10 * DAY, "pr".into(), "a/b".into()));
        p.covered_from = now - 30 * DAY;
        p.backfill = Some(GithubWalk { from: now - 30 * DAY, to: now - 20 * DAY, end: now - 20 * DAY, page: 2, fetched: 100 });
        prune_github_store(&mut p, now);
        assert_eq!(p.commits.keys().cloned().collect::<Vec<_>>(), vec!["kept000"]);
        assert!(p.events.is_empty());
        assert_eq!(p.covered_from, now - GITHUB_WINDOW_MS);
        assert!(p.backfill.is_none());

        // Cadence & backoff
        let mut c = empty_github_store();
        assert!(github_refresh_due(&c, now));
        c.attempted_at = now - GITHUB_REFRESH_MS + 1;
        c.fetched_at = now - GITHUB_REFRESH_MS + 1;
        c.commits_at = now - HOUR;
        c.covered_from = now - GITHUB_WINDOW_MS;
        assert!(github_coverage_complete(&c, now));
        assert!(!github_refresh_due(&c, now));
        c.attempted_at = now - GITHUB_REFRESH_MS;
        c.fetched_at = now - GITHUB_REFRESH_MS;
        assert!(github_refresh_due(&c, now));
        c.covered_from = now - DAY;
        c.attempted_at = now - GITHUB_BACKFILL_MS;
        c.fetched_at = now - GITHUB_BACKFILL_MS;
        assert!(!github_coverage_complete(&c, now));
        assert!(github_refresh_due(&c, now));
        c.attempted_at = now - 4000;
        c.fetched_at = now - DAY;
        c.error = "commits fetch failed".into();
        c.fail_count = 1;
        assert_eq!(github_refresh_interval(&c, now), 2 * GITHUB_BACKFILL_MS);
        assert!(!github_refresh_due(&c, now));
        c.fail_count = 3;
        assert_eq!(github_refresh_interval(&c, now), GITHUB_REFRESH_MS);
        c.fail_count = 12;
        assert_eq!(github_refresh_interval(&c, now), GITHUB_REFRESH_MS);
        c.attempted_at = now + 5000;
        assert!(github_refresh_due(&c, now));
        c.error.clear();
        c.fail_count = 0;
        c.covered_from = now - GITHUB_WINDOW_MS;
        c.forward = Some(GithubWalk { from: now - DAY, to: now, end: now, page: 3, fetched: 200 });
        assert_eq!(github_refresh_interval(&c, now), GITHUB_BACKFILL_MS);
    }

    #[test]
    fn cells_counts_and_remote_validation() {
        let now = test_now();
        let days = day_starts(now, 7);
        let stamp = Local.with_ymd_and_hms(2026, 9, 3, 14, 30, 0).earliest().unwrap().timestamp_millis();
        let mut store = empty_github_store();
        store.commits.insert("aaaaaaa".into(), (stamp, "nixfred/blip".into()));
        store.commits.insert("bbbbbbb".into(), (stamp + MINUTE, "nixfred/atmos".into()));
        store.events.insert("1".into(), (stamp + 2 * MINUTE, "pr".into(), "nixfred/blip".into()));
        store.events.insert("2".into(), (now - 30 * MINUTE, "comment".into(), "nixfred/blip".into()));
        store.events.insert("3".into(), (now - 8 * DAY, "issue".into(), "nixfred/blip".into()));

        let cells = github_cells(&store, &days, activity_cell_index);
        assert_eq!(cells.len(), 168);
        let idx = activity_cell_index(stamp, &days) as usize;
        assert_eq!(cells[idx].total, 3);
        assert_eq!(cells[idx].by_kind["commit"], 2);
        assert_eq!(cells[idx].by_kind["pr"], 1);
        assert_eq!(cells[idx].by_repo["nixfred/blip"], 2);
        assert_eq!(cells[idx].by_repo["nixfred/atmos"], 1);
        assert_eq!(cells.iter().map(|c| c.total).sum::<u32>(), 4);

        let counts = github_counts(&store, days[6], days[0]);
        assert_eq!(counts.get("commit"), Some(&WeekCount { week: 2, today: Some(0) }));
        assert_eq!(counts.get("pr"), Some(&WeekCount { week: 1, today: Some(0) }));
        assert_eq!(counts.get("comment"), Some(&WeekCount { week: 1, today: Some(1) }));
        assert!(!counts.contains_key("issue"));

        assert_eq!(github_repo_from_remote("https://github.com/TechLuddite/luddite-infomarchy.git"), "TechLuddite/luddite-infomarchy");
        assert_eq!(github_repo_from_remote("git@github.com:nixfred/infomarchy.git"), "nixfred/infomarchy");
        assert_eq!(github_repo_from_remote("ssh://git@github.com/nixfred/blip"), "nixfred/blip");
        assert_eq!(github_repo_from_remote("https://ghp_notarealtoken@github.com/owner/repo.git"), "owner/repo");
        assert_eq!(github_repo_from_remote("https://evil.example/owner/repo.git"), "");
        assert_eq!(github_repo_from_remote("https://github.com.evil.example/owner/repo"), "");
        assert_eq!(github_repo_from_remote("https://github.com/owner/repo/extra"), "");
        assert_eq!(github_repo_from_remote("git@github.com:../etc"), "");
        // P0-2: non-ASCII git remotes must never panic on UTF-8 boundaries
        assert_eq!(github_repo_from_remote("git@github.com:o/réabc"), "");
        assert_eq!(github_repo_from_remote("git@github.com:o/ré.git"), "");
        assert_eq!(github_repo_from_remote("https://github.com/o/日本語"), "");
        assert_eq!(github_repo_from_remote("git@github.com:o/é"), "");

        assert!(github_fetch_enabled(None));
        assert!(github_fetch_enabled(Some("0")));
        assert!(!github_fetch_enabled(Some("1")));
    }

    #[tokio::test]
    async fn refresh_first_fill_backfill_forward_burst_and_incomplete() {
        let now = test_now();
        let days = day_starts(now, 7);

        // 1. First fill (test 26)
        let commits: Vec<(String, i64, String)> =
            (0..200).map(|i| (sha(i), now - i as i64 * 20 * MINUTE, "nixfred/blip".into())).collect();
        let calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_c = calls.clone();
        let commits_c = commits.clone();
        let mut store = empty_github_store();
        refresh_github_activity(
            &mut store,
            now,
            move |cmd, _| {
                let calls_c = calls_c.clone();
                let commits_c = commits_c.clone();
                async move {
                    calls_c.lock().unwrap().push(cmd.clone());
                    if cmd.get(2).map(String::as_str) == Some("user") {
                        return "nixfred\n".into();
                    }
                    let page: usize = parse_cmd_arg(&cmd, "-F", "page=").parse().unwrap_or(1);
                    if cmd.get(4).is_some_and(|s| s.starts_with("/users/")) {
                        if page == 1 {
                            let evs: Vec<(String, &str, i64, &str)> = (0..100)
                                .map(|i| ((1000 - i).to_string(), if i % 2 == 1 { "PushEvent" } else { "PullRequestEvent" }, now - i as i64 * MINUTE, "nixfred/blip"))
                                .collect();
                            let refs: Vec<(&str, &str, i64, &str)> = evs.iter().map(|(a, b, c, d)| (a.as_str(), *b, *c, *d)).collect();
                            return events_json(&refs);
                        }
                        return events_json(&[("12", "IssuesEvent", now - 2 * DAY, "nixfred/atmos")]);
                    }
                    if cmd.get(4).map(String::as_str) == Some("search/commits") {
                        let slice = if page == 1 { &commits_c[0..100] } else { &commits_c[100..200] };
                        let refs: Vec<(&str, i64, &str)> = slice.iter().map(|(a, b, c)| (a.as_str(), *b, c.as_str())).collect();
                        return commits_json(&refs, 450, false);
                    }
                    String::new()
                }
            },
            true,
        )
        .await;
        assert_eq!(store.login, "nixfred");
        assert_eq!(store.error, "");
        assert_eq!(store.fetched_at, now);
        assert_eq!(store.ok_at, now);
        assert_eq!(store.commits.len(), 200);
        assert_eq!(store.events.len(), 51);
        assert_eq!(store.newest_event_id, "1000");
        assert_eq!(store.commits_at, 0);
        assert_eq!(store.covered_from, 0);
        assert_eq!(store.forward, Some(GithubWalk { from: now - GITHUB_WINDOW_MS, to: now, end: now, page: 3, fetched: 200 }));
        assert!(store.backfill.is_none());
        assert!(!github_coverage_complete(&store, now));
        assert_eq!(github_refresh_interval(&store, now), GITHUB_BACKFILL_MS);
        let snap = github_snapshot(&store, now, &days, activity_cell_index, true);
        assert_eq!(snap.state, "ok");
        assert_eq!(snap.coverage, "partial");
        {
            let recorded = calls.lock().unwrap();
            assert_eq!(recorded.iter().filter(|c| c.get(4).is_some_and(|s| s.starts_with("/users/"))).count(), 2);
            assert_eq!(recorded.iter().filter(|c| c.get(4).map(String::as_str) == Some("search/commits")).count(), 2);
        }

        // 2. Backfill walk with timestamp ties (test 27)
        let tied = now - 3 * DAY;
        let older: Vec<(String, i64, String)> = (0..250)
            .map(|i| (sha(1000 + i), if i < 240 { tied } else { tied - (i as i64 - 239) * HOUR }, "nixfred/atmos".into()))
            .collect();
        let pages_seen: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
        let mut bstore = ready_store(now);
        bstore.covered_from = now - DAY;
        bstore.attempted_at = now - GITHUB_BACKFILL_MS;
        bstore.fetched_at = now - GITHUB_BACKFILL_MS;
        let win_iso = iso_stamp(now - GITHUB_WINDOW_MS);
        let run_backfill = |older: Vec<(String, i64, String)>, pages_seen: Arc<Mutex<Vec<u32>>>, win_iso: String| {
            move |cmd: Vec<String>, _| {
                let older = older.clone();
                let pages_seen = pages_seen.clone();
                let win_iso = win_iso.clone();
                async move {
                    if cmd.get(4).is_some_and(|s| s.starts_with("/users/")) {
                        return "[]".into();
                    }
                    let page: usize = parse_cmd_arg(&cmd, "-F", "page=").parse().unwrap_or(1);
                    let (from, _) = parse_range(&cmd);
                    if from != win_iso {
                        return commits_json(&[], 0, false);
                    }
                    pages_seen.lock().unwrap().push(page as u32);
                    let start = (page - 1) * 100;
                    let end = (page * 100).min(older.len());
                    let refs: Vec<(&str, i64, &str)> =
                        if start < older.len() { older[start..end].iter().map(|(a, b, c)| (a.as_str(), *b, c.as_str())).collect() } else { vec![] };
                    commits_json(&refs, 250, false)
                }
            }
        };
        refresh_github_activity(&mut bstore, now, run_backfill(older.clone(), pages_seen.clone(), win_iso.clone()), true).await;
        assert_eq!(bstore.commits.len(), 200);
        assert_eq!(bstore.backfill, Some(GithubWalk { from: now - GITHUB_WINDOW_MS, to: now - DAY, end: now - DAY, page: 3, fetched: 200 }));
        assert_eq!(bstore.covered_from, now - GITHUB_REFRESH_MS - 48 * HOUR);
        assert!(bstore.forward.is_none());
        let later = now + GITHUB_BACKFILL_MS;
        assert!(github_refresh_due(&bstore, later));
        refresh_github_activity(&mut bstore, later, run_backfill(older, pages_seen.clone(), win_iso), true).await;
        assert_eq!(bstore.commits.len(), 250);
        assert!(bstore.backfill.is_none());
        assert!(github_coverage_complete(&bstore, later));
        assert_eq!(github_refresh_interval(&bstore, later), GITHUB_REFRESH_MS);
        assert_eq!(*pages_seen.lock().unwrap(), vec![1, 2, 3, 4]);

        // 3. Incomplete search never advances coverage (test 29)
        let mut inc = ready_store(now);
        inc.covered_from = now - DAY;
        refresh_github_activity(
            &mut inc,
            now,
            move |cmd, _| async move {
                if cmd.get(4).is_some_and(|s| s.starts_with("/users/")) {
                    "[]".into()
                } else {
                    commits_json(&[(&sha(3000), now - HOUR, "nixfred/blip")], 1, true)
                }
            },
            true,
        )
        .await;
        assert!(inc.commits.contains_key(&sha(3000)));
        assert_eq!(inc.covered_from, now - DAY);
        assert_eq!(inc.commits_at, now - GITHUB_REFRESH_MS);
        assert_eq!(inc.forward.as_ref().unwrap().page, 1);
        assert_eq!(inc.backfill.as_ref().unwrap().page, 1);
    }

    #[tokio::test]
    async fn refresh_events_reconcile_account_change_errors_and_states() {
        let now = test_now();
        let days = day_starts(now, 7);

        // Events paging stops at known id (test 30) & failed page preserves newestEventId (test 31)
        let mut estore = ready_store(now);
        estore.newest_event_id = "550".into();
        refresh_github_activity(
            &mut estore,
            now,
            move |cmd, _| async move {
                let page: usize = parse_cmd_arg(&cmd, "-F", "page=").parse().unwrap_or(1);
                if cmd.get(4).is_some_and(|s| s.starts_with("/users/")) {
                    if page == 1 {
                        let evs: Vec<(String, &str, i64, &str)> =
                            (0..100).map(|i| ((700 - i).to_string(), "IssueCommentEvent", now - i as i64 * MINUTE, "nixfred/blip")).collect();
                        let refs: Vec<(&str, &str, i64, &str)> = evs.iter().map(|(a, b, c, d)| (a.as_str(), *b, *c, *d)).collect();
                        return events_json(&refs);
                    }
                    return events_json(&[
                        ("600", "PullRequestEvent", now - 100 * MINUTE, "nixfred/blip"),
                        ("500", "IssuesEvent", now - 200 * MINUTE, "nixfred/blip"),
                    ]);
                }
                commits_json(&[], 0, false)
            },
            true,
        )
        .await;
        assert_eq!(estore.events.len(), 101);
        assert_eq!(estore.newest_event_id, "700");
        assert_eq!(estore.error, "");

        let mut broken = ready_store(now);
        broken.newest_event_id = "100".into();
        refresh_github_activity(
            &mut broken,
            now,
            move |cmd, _| async move {
                let page: usize = parse_cmd_arg(&cmd, "-F", "page=").parse().unwrap_or(1);
                if cmd.get(4).is_some_and(|s| s.starts_with("/users/")) {
                    if page == 1 {
                        let evs: Vec<(String, &str, i64, &str)> =
                            (0..100).map(|i| ((900 - i).to_string(), "IssuesEvent", now - i as i64 * MINUTE, "nixfred/blip")).collect();
                        let refs: Vec<(&str, &str, i64, &str)> = evs.iter().map(|(a, b, c, d)| (a.as_str(), *b, *c, *d)).collect();
                        return events_json(&refs);
                    }
                    return String::new();
                }
                commits_json(&[], 0, false)
            },
            true,
        )
        .await;
        assert_eq!(broken.events.len(), 100);
        assert_eq!(broken.error, "events fetch failed");
        assert_eq!(broken.newest_event_id, "100");
        assert_eq!(broken.fetched_at, now);

        // Reconcile (test 33)
        let mut rstore = ready_store(now);
        rstore.reconciled_at = now - GITHUB_RECONCILE_MS;
        let seen_backfill = Arc::new(Mutex::new(false));
        let sb = seen_backfill.clone();
        let expected_range = format!("author-date:{}..{}", iso_stamp(now - GITHUB_WINDOW_MS), iso_stamp(now - GITHUB_REFRESH_MS));
        refresh_github_activity(
            &mut rstore,
            now,
            move |cmd, _| {
                let sb = sb.clone();
                let expected_range = expected_range.clone();
                async move {
                    if cmd.join(" ").contains(&expected_range) {
                        *sb.lock().unwrap() = true;
                    }
                    if cmd.get(4).is_some_and(|s| s.starts_with("/users/")) { "[]".into() } else { commits_json(&[], 0, false) }
                }
            },
            true,
        )
        .await;
        assert!(*seen_backfill.lock().unwrap());
        assert_eq!(rstore.reconciled_at, now);
        assert!(github_coverage_complete(&rstore, now));

        // Account change resets rows (test 34)
        let mut astore = ready_store(now);
        astore.login = "alice".into();
        astore.login_checked_at = now - 2 * GITHUB_LOGIN_TTL_MS;
        astore.commits.insert("deadbeef".into(), (now - HOUR, "alice/private".into()));
        refresh_github_activity(
            &mut astore,
            now,
            move |cmd, _| async move {
                if cmd.get(2).map(String::as_str) == Some("user") {
                    "bob".into()
                } else if cmd.get(4).is_some_and(|s| s.starts_with("/users/")) {
                    "[]".into()
                } else {
                    commits_json(&[], 0, false)
                }
            },
            true,
        )
        .await;
        assert_eq!(astore.login, "bob");
        assert!(!astore.commits.contains_key("deadbeef"));

        // Both feeds fail + stale grace period (test 35)
        let mut fstore = ready_store(now);
        fstore.fetched_at = now - DAY;
        fstore.ok_at = now - DAY;
        fstore.commits.insert("cccccccc".into(), (now - 2 * HOUR, "nixfred/blip".into()));
        refresh_github_activity(&mut fstore, now, |_, _| async { String::new() }, true).await;
        assert_eq!(fstore.error, "events+commits fetch failed");
        assert_eq!(fstore.fetched_at, now - DAY);
        assert_eq!(github_snapshot(&fstore, now, &days, activity_cell_index, true).state, "stale");
        fstore.ok_at = now - GITHUB_STALE_AFTER_MS + 1;
        assert_eq!(github_snapshot(&fstore, now, &days, activity_cell_index, true).state, "ok");
        fstore.ok_at = now - GITHUB_STALE_AFTER_MS;
        assert_eq!(github_snapshot(&fstore, now, &days, activity_cell_index, true).state, "stale");
        fstore.commits.clear();
        assert_eq!(github_snapshot(&fstore, now, &days, activity_cell_index, true).state, "unavailable");

        // Unauthenticated, missing, pending (tests 36, 37, 38)
        let mut unauth = empty_github_store();
        refresh_github_activity(
            &mut unauth,
            now,
            |_, _| async { "To get started with GitHub CLI, please run: gh auth login".into() },
            true,
        )
        .await;
        assert_eq!(unauth.error, "gh not authenticated");
        assert!(!github_refresh_due(&unauth, now + 4000));
        assert_eq!(github_snapshot(&unauth, now, &days, activity_cell_index, true).state, "unauthenticated");

        let mut missing = empty_github_store();
        refresh_github_activity(&mut missing, now, |_, _| async { String::new() }, false).await;
        assert_eq!(missing.error, "gh not installed");
        assert_eq!(github_snapshot(&missing, now, &days, activity_cell_index, false).state, "missing");

        let mut pending = empty_github_store();
        pending.login = "nixfred".into();
        assert_eq!(github_snapshot(&pending, now, &days, activity_cell_index, true).state, "pending");
        pending.error = "commits fetch failed".into();
        assert_eq!(github_snapshot(&pending, now, &days, activity_cell_index, true).state, "unavailable");
    }
}
