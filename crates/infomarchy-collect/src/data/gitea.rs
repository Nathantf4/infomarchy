//! GITEA · LAST 7 DAYS (`gitea-activity.ts`): `tea/config.yml` parsing,
//! `GITEA_HOST` / `GITEA_TOKEN` / `INFOMARCHY_GITEA_LOGIN` / `INFOMARCHY_SKIP_GITEA`,
//! direct `reqwest` HTTP API (no redirects!), SHA-256 cache key, `gitea-activity.json`
//! (0600 atomic), exponential backoff `min(5, 2^(fail-1))` min, 15m stale.

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use chrono::DateTime;
use indexmap::IndexMap;
use infomarchy_core::heatmap::{ForgeCell, ForgeHeatmap, WeekCount, HEATMAP_CELLS};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::context::CollectContext;
use crate::data::heatmap::activity_cell_index;

pub const GITEA_KINDS: &[&str] = &["push", "pr", "review", "issue", "comment", "other"];
pub const GITEA_MAX_BYTES: usize = 4 * 1024 * 1024;
const WINDOW_MS: i64 = 7 * 86_400_000 + 3_600_000;
const MAX_ROWS: usize = 6000;
const PAGE_SIZE: usize = 100;
const MAX_WALK_PAGE: u32 = 60;
const HTTP_TIMEOUT_MS: u64 = 4000;
const LOGIN_TTL_MS: i64 = 86_400_000;
const RECONCILE_MS: i64 = 6 * 3_600_000;
const STALE_AFTER_MS: i64 = 15 * 60_000;
const MAX_TEA_CONFIG_BYTES: usize = 256 * 1024;

const ERRORS: &[&str] = &[
    "authentication failed",
    "fetch failed",
    "invalid response",
    "response too large",
    "activity limit reached",
];

static RE_LOGIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,99}$").unwrap());
static RE_EVENT_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{1,24}$").unwrap());
static RE_REPO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^\s/\x00-\x1f]+/[^\s/\x00-\x1f]+$").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GiteaConfigState {
    Ready,
    Missing,
    Configuration,
    Disabled,
}

impl GiteaConfigState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Missing => "missing",
            Self::Configuration => "configuration",
            Self::Disabled => "disabled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GiteaConfig {
    pub state: GiteaConfigState,
    pub url: String,
    pub token: String,
    pub key: String,
    pub error: String,
}

#[derive(Debug, Clone, Default)]
pub struct GiteaEnv {
    pub skip_gitea: bool,
    pub gitea_host: Option<String>,
    pub gitea_token: Option<String>,
    pub gitea_login: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GiteaWalk {
    pub page: u32,
    pub stop: String,
    pub head: String,
    pub from: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GiteaStore {
    pub key: String,
    pub login: String,
    pub login_checked_at: i64,
    pub attempted_at: i64,
    pub fetched_at: i64,
    pub ok_at: i64,
    pub fail_count: u32,
    pub error: String,
    pub covered_from: i64,
    pub reconciled_at: i64,
    pub head: String,
    pub walk: Option<GiteaWalk>,
    pub events: IndexMap<String, (i64, String, String)>,
}

/// Abstract HTTP response returned by a [`GiteaFetch`] implementation (production
/// `reqwest` or unit-test mock).
#[derive(Debug, Clone)]
pub struct GiteaHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

pub fn empty_gitea_store(key: &str) -> GiteaStore {
    GiteaStore { key: key.to_owned(), ..Default::default() }
}

/// Validate & normalize a Gitea base URL (`giteaBaseUrl`).
pub fn gitea_base_url(raw: &str) -> String {
    if raw.is_empty()
        || raw.len() > 2048
        || raw.chars().any(|c| c.is_whitespace() || c == '\\' || (c as u32) < 0x20)
    {
        return String::new();
    }
    let with_scheme = if raw.contains("://") { raw.to_owned() } else { format!("https://{raw}") };
    let Ok(url) = reqwest::Url::parse(&with_scheme) else { return String::new() };
    if !matches!(url.scheme(), "http" | "https") {
        return String::new();
    }
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return String::new();
    }
    url.as_str().trim_end_matches('/').to_owned()
}

fn valid_token(t: &str) -> bool {
    !t.is_empty() && t.len() <= 4096 && !t.chars().any(|c| c.is_whitespace() || (c as u32) < 0x20)
}

#[derive(Debug, Clone)]
struct TeaLogin {
    name: String,
    url: String,
    token: String,
    is_default: bool,
}

/// Resolve Gitea server + credentials from `tea/config.yml` and env vars.
pub fn gitea_config(text: Option<&str>, env: &GiteaEnv) -> GiteaConfig {
    let unavailable = |state: GiteaConfigState, error: &str| GiteaConfig {
        state,
        url: String::new(),
        token: String::new(),
        key: String::new(),
        error: error.to_owned(),
    };
    if env.skip_gitea {
        return unavailable(GiteaConfigState::Disabled, "");
    }

    let mut logins: Vec<TeaLogin> = Vec::new();
    if let Some(yaml) = text
        && !yaml.is_empty()
        && yaml.len() <= MAX_TEA_CONFIG_BYTES
    {
        match parse_yaml_subset(yaml) {
            Ok(val) => {
                if let Some(arr) = val.get("logins").and_then(|v| v.as_array()) {
                    for item in arr.iter().filter_map(|v| v.as_object()).take(100) {
                        logins.push(TeaLogin {
                            name: item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
                            url: item.get("url").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
                            token: item.get("token").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
                            is_default: item.get("default").and_then(|v| v.as_bool()) == Some(true),
                        });
                    }
                }
            }
            Err(_) => return unavailable(GiteaConfigState::Configuration, "cannot read tea config"),
        }
    }

    let host_env = env.gitea_host.as_deref().filter(|s| !s.is_empty());
    let token_env = env.gitea_token.as_deref().filter(|s| !s.is_empty());
    let login_env = env.gitea_login.as_deref().filter(|s| !s.is_empty());

    let host = host_env.map(gitea_base_url).unwrap_or_default();
    if host_env.is_some() && host.is_empty() {
        return unavailable(GiteaConfigState::Configuration, "invalid GITEA_HOST");
    }
    if token_env.is_some() && host.is_empty() {
        return unavailable(GiteaConfigState::Configuration, "GITEA_TOKEN needs GITEA_HOST");
    }

    let mut selected: Option<&TeaLogin> = None;
    if let Some(want_login) = login_env {
        let matches: Vec<&TeaLogin> = logins.iter().filter(|l| l.name == want_login).collect();
        if matches.len() != 1 {
            return unavailable(GiteaConfigState::Configuration, "select an existing tea login");
        }
        let chosen = matches[0];
        if !host.is_empty() && gitea_base_url(&chosen.url) != host {
            return unavailable(GiteaConfigState::Configuration, "GITEA_HOST and tea login differ");
        }
        selected = Some(chosen);
    } else if !( !host.is_empty() && token_env.is_some() ) {
        let matches: Vec<&TeaLogin> = if !host.is_empty() {
            logins.iter().filter(|l| gitea_base_url(&l.url) == host).collect()
        } else {
            logins.iter().collect()
        };
        let defaults: Vec<&TeaLogin> = matches.iter().copied().filter(|l| l.is_default).collect();
        selected = if defaults.len() == 1 {
            Some(defaults[0])
        } else if matches.len() == 1 {
            Some(matches[0])
        } else {
            None
        };
        if selected.is_none() && !matches.is_empty() {
            return unavailable(GiteaConfigState::Configuration, "set INFOMARCHY_GITEA_LOGIN to a tea login name");
        }
    }

    let url = if !host.is_empty() {
        host.clone()
    } else {
        selected.map(|s| gitea_base_url(&s.url)).unwrap_or_default()
    };
    let token = token_env
        .map(str::to_owned)
        .or_else(|| selected.map(|s| s.token.clone()))
        .unwrap_or_default();
    if url.is_empty() || !valid_token(&token) {
        let st = if !logins.is_empty() || !host.is_empty() {
            GiteaConfigState::Configuration
        } else {
            GiteaConfigState::Missing
        };
        return unavailable(st, "run tea login add");
    }

    let sel_name = selected.map(|s| s.name.as_str()).unwrap_or("");
    let key_payload = serde_json::to_string(&[url.as_str(), sel_name, token.as_str()]).unwrap_or_default();
    let key = sha256_hex(key_payload.as_bytes());
    GiteaConfig { state: GiteaConfigState::Ready, url, token, key, error: String::new() }
}

fn stamp_num(v: Option<&serde_json::Value>) -> i64 {
    match v {
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
            .filter(|&x| x > 0)
            .unwrap_or(0),
        _ => 0,
    }
}

fn valid_login_name(v: Option<&serde_json::Value>) -> String {
    match v {
        Some(serde_json::Value::String(s)) if RE_LOGIN.is_match(s) => s.clone(),
        _ => String::new(),
    }
}

fn valid_event_id_val(v: Option<&serde_json::Value>) -> String {
    const MAX_SAFE_INT: f64 = 9_007_199_254_740_991.0;
    match v {
        Some(serde_json::Value::String(s)) if RE_EVENT_ID.is_match(s) => s.clone(),
        Some(serde_json::Value::Number(n)) => {
            if let Some(u) = n.as_u64() {
                if (u as f64) <= MAX_SAFE_INT {
                    let s = u.to_string();
                    if RE_EVENT_ID.is_match(&s) { s } else { String::new() }
                } else {
                    String::new()
                }
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= MAX_SAFE_INT {
                    let s = (f as u64).to_string();
                    if RE_EVENT_ID.is_match(&s) { s } else { String::new() }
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

fn valid_repo_name(v: Option<&serde_json::Value>) -> String {
    match v {
        Some(serde_json::Value::String(s)) if s.len() <= 240 && RE_REPO.is_match(s) => s.clone(),
        _ => String::new(),
    }
}

pub fn parse_gitea_store(text: Option<&str>, key: &str) -> GiteaStore {
    let mut store = empty_gitea_store(key);
    let Some(text) = text else { return store };
    if key.is_empty() || text.is_empty() || text.len() > GITEA_MAX_BYTES {
        return store;
    }
    let Ok(raw) = serde_json::from_str::<serde_json::Value>(text) else {
        return empty_gitea_store(key);
    };
    let Some(obj) = raw.as_object() else { return empty_gitea_store(key) };
    if obj.get("key").and_then(|v| v.as_str()) != Some(key) {
        return empty_gitea_store(key);
    }
    store.login = valid_login_name(obj.get("login"));
    store.login_checked_at = stamp_num(obj.get("loginCheckedAt"));
    store.attempted_at = stamp_num(obj.get("attemptedAt"));
    store.fetched_at = stamp_num(obj.get("fetchedAt"));
    store.ok_at = stamp_num(obj.get("okAt"));
    store.covered_from = stamp_num(obj.get("coveredFrom"));
    store.reconciled_at = stamp_num(obj.get("reconciledAt"));
    store.fail_count = (stamp_num(obj.get("failCount")) as u32).min(16);
    store.error = obj
        .get("error")
        .and_then(|v| v.as_str())
        .filter(|e| ERRORS.contains(e))
        .unwrap_or("")
        .to_owned();
    store.head = valid_event_id_val(obj.get("head"));
    if let Some(w) = obj.get("walk").and_then(|v| v.as_object()) {
        let page = w.get("page").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let from = stamp_num(w.get("from"));
        if (1..=MAX_WALK_PAGE).contains(&page) && from > 0 {
            store.walk = Some(GiteaWalk {
                page,
                stop: valid_event_id_val(w.get("stop")),
                head: valid_event_id_val(w.get("head")),
                from,
            });
        }
    }
    if let Some(ev_map) = obj.get("events").and_then(|v| v.as_object()) {
        for (id, row) in ev_map.iter().take(MAX_ROWS) {
            if !RE_EVENT_ID.is_match(id) {
                continue;
            }
            let Some(arr) = row.as_array() else { continue };
            let ts = stamp_num(arr.first());
            let kind = arr.get(1).and_then(|v| v.as_str()).unwrap_or("");
            let repo = valid_repo_name(arr.get(2));
            if ts > 0 && GITEA_KINDS.contains(&kind) && !repo.is_empty() {
                store.events.insert(id.clone(), (ts, kind.to_owned(), repo));
            }
        }
    }
    store
}

pub fn gitea_event_kind(op_type: Option<&str>) -> &'static str {
    match op_type.unwrap_or("") {
        "commit_repo" => "push",
        "create_pull_request"
        | "merge_pull_request"
        | "close_pull_request"
        | "reopen_pull_request"
        | "pull_request_ready_for_review"
        | "auto_merge_pull_request" => "pr",
        "approve_pull_request" | "reject_pull_request" | "pull_review_dismissed" => "review",
        "create_issue" | "close_issue" | "reopen_issue" => "issue",
        "comment_issue" | "comment_pull" => "comment",
        "create_repo"
        | "rename_repo"
        | "star_repo"
        | "watch_repo"
        | "transfer_repo"
        | "push_tag"
        | "delete_tag"
        | "delete_branch"
        | "publish_release" => "other",
        _ => "",
    }
}

pub fn gitea_refresh_due(store: &GiteaStore, now: i64) -> bool {
    let interval = if store.fail_count > 0 {
        let shift = (store.fail_count - 1).min(8);
        5i64.min(1i64 << shift) * 60_000
    } else if store.walk.is_some() {
        60_000
    } else {
        5 * 60_000
    };
    store.attempted_at == 0 || now < store.attempted_at || now - store.attempted_at >= interval
}

fn percent_encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn call_api<F, Fut>(config: &GiteaConfig, path: &str, fetcher: &F) -> Result<serde_json::Value, &'static str>
where
    F: Fn(String, String) -> Fut,
    Fut: Future<Output = Result<GiteaHttpResponse, String>>,
{
    let url = format!("{}/api/v1{path}", config.url);
    let auth = format!("token {}", config.token);
    let resp = fetcher(url, auth).await.map_err(|_| "fetch failed")?;
    if !(200..300).contains(&resp.status) {
        return Err(if resp.status == 401 || resp.status == 403 {
            "authentication failed"
        } else {
            "fetch failed"
        });
    }
    if resp.body.len() > GITEA_MAX_BYTES {
        return Err("response too large");
    }
    serde_json::from_slice(&resp.body).map_err(|_| "invalid response")
}

/// Walk up to 2 pages per attempt. Never panics or exposes raw errors/tokens.
pub async fn refresh_gitea_activity<F, Fut>(store: &mut GiteaStore, config: &GiteaConfig, now: i64, fetcher: F)
where
    F: Fn(String, String) -> Fut,
    Fut: Future<Output = Result<GiteaHttpResponse, String>>,
{
    if config.state != GiteaConfigState::Ready {
        return;
    }
    if store.key != config.key {
        *store = empty_gitea_store(&config.key);
    }
    store.attempted_at = now;

    let res: Result<(), &'static str> = async {
        if store.login.is_empty() || now < store.login_checked_at || now - store.login_checked_at >= LOGIN_TTL_MS {
            let user = call_api(config, "/user", &fetcher).await?;
            let login = valid_login_name(user.get("login"));
            if login.is_empty() {
                return Err("invalid response");
            }
            if !store.login.is_empty() && store.login != login {
                *store = empty_gitea_store(&config.key);
                store.attempted_at = now;
            }
            store.login = login;
            store.login_checked_at = now;
        }

        let floor = now - WINDOW_MS;
        if store.walk.is_none() {
            let reconcile = store.covered_from == 0 || now - store.reconciled_at >= RECONCILE_MS;
            store.walk = Some(GiteaWalk {
                page: 1,
                stop: if reconcile { String::new() } else { store.head.clone() },
                head: String::new(),
                from: floor,
            });
        }

        for _ in 0..2 {
            let Some(mut walk) = store.walk.clone() else { break };
            let encoded_login = percent_encode_uri_component(&store.login);
            let path = format!(
                "/users/{encoded_login}/activities/feeds?only-performed-by=true&limit={PAGE_SIZE}&page={}",
                walk.page
            );
            let val = call_api(config, &path, &fetcher).await?;
            let rows = val.as_array().ok_or("invalid response")?;
            if rows.len() > PAGE_SIZE {
                return Err("invalid response");
            }
            let mut ended = rows.is_empty();
            for row in rows {
                let obj = row.as_object().ok_or("invalid response")?;
                let id = valid_event_id_val(obj.get("id"));
                let ts = obj
                    .get("created")
                    .and_then(|v| v.as_str())
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.timestamp_millis())
                    .ok_or("invalid response")?;
                if id.is_empty() {
                    return Err("invalid response");
                }
                if walk.head.is_empty() {
                    walk.head = id.clone();
                }
                if id == walk.stop || ts < walk.from {
                    ended = true;
                }
                let kind = gitea_event_kind(obj.get("op_type").and_then(|v| v.as_str()));
                let repo = valid_repo_name(obj.get("repo").and_then(|r| r.get("full_name")));
                let actor = valid_login_name(obj.get("act_user").and_then(|a| a.get("login")));
                if ts >= floor
                    && ts <= now
                    && !kind.is_empty()
                    && !repo.is_empty()
                    && actor.eq_ignore_ascii_case(&store.login)
                {
                    store.events.insert(id, (ts, kind.to_owned(), repo));
                }
            }
            store.fetched_at = now;
            if ended {
                if !walk.head.is_empty() {
                    store.head = walk.head;
                }
                if walk.stop.is_empty() {
                    store.covered_from = walk.from;
                    store.reconciled_at = now;
                }
                store.walk = None;
            } else if walk.page >= MAX_WALK_PAGE {
                store.walk = None;
                store.covered_from = 0;
                return Err("activity limit reached");
            } else {
                walk.page += 1;
                store.walk = Some(walk);
            }
        }
        Ok(())
    }
    .await;

    match res {
        Ok(()) => {
            store.error.clear();
            store.fail_count = 0;
            store.ok_at = now;
        }
        Err(msg) => {
            let safe_msg = if ERRORS.contains(&msg) { msg } else { "fetch failed" };
            if safe_msg == "authentication failed" {
                let prev_fails = store.fail_count;
                *store = empty_gitea_store(&config.key);
                store.attempted_at = now;
                store.fail_count = prev_fails;
            }
            store.error = safe_msg.to_owned();
            store.fail_count = (store.fail_count + 1).min(16);
        }
    }

    let floor = now - WINDOW_MS;
    let mut recent: Vec<(String, (i64, String, String))> = store
        .events
        .drain(..)
        .filter(|(_, (ts, _, _))| *ts >= floor && *ts <= now)
        .collect();
    recent.sort_by_key(|a| std::cmp::Reverse(a.1.0));
    if recent.len() > MAX_ROWS {
        store.covered_from = recent[MAX_ROWS - 1].1.0;
        recent.truncate(MAX_ROWS);
    }
    store.events = recent.into_iter().collect();
}

pub fn gitea_snapshot(
    store: &GiteaStore,
    config: &GiteaConfig,
    now: i64,
    days: &[i64],
    cell_index: impl Fn(i64, &[i64]) -> i32,
) -> ForgeHeatmap {
    let empty = empty_gitea_store(&config.key);
    let active = if config.state != GiteaConfigState::Ready || store.key != config.key {
        &empty
    } else {
        store
    };

    let mut state = if config.state == GiteaConfigState::Ready {
        "ok"
    } else {
        config.state.as_str()
    };
    if state == "ok" {
        if active.error == "authentication failed" {
            state = "unauthenticated";
        } else if active.fetched_at <= 0 {
            state = if !active.error.is_empty() { "unavailable" } else { "pending" };
        } else if !active.error.is_empty() && (active.ok_at <= 0 || now - active.ok_at >= STALE_AFTER_MS) {
            state = "stale";
        }
    }

    let mut cells = vec![ForgeCell::default(); HEATMAP_CELLS];
    let mut counts: BTreeMap<String, WeekCount> = GITEA_KINDS
        .iter()
        .map(|k| ((*k).to_owned(), WeekCount { week: 0, today: Some(0) }))
        .collect();

    if config.state == GiteaConfigState::Ready && store.key == config.key {
        let today_start = days.get(6).copied().unwrap_or(now);
        for (ts, kind, repo) in active.events.values() {
            let idx = cell_index(*ts, days);
            if *ts > now || !(0..HEATMAP_CELLS as i32).contains(&idx) {
                continue;
            }
            let cell = &mut cells[idx as usize];
            cell.total += 1;
            *cell.by_kind.entry(kind.clone()).or_insert(0) += 1;
            *cell.by_repo.entry(repo.clone()).or_insert(0) += 1;
            if let Some(c) = counts.get_mut(kind) {
                c.week += 1;
                if *ts >= today_start {
                    *c.today.get_or_insert(0) += 1;
                }
            }
        }
    }

    let error = if !config.error.is_empty() {
        config.error.clone()
    } else {
        active.error.clone()
    };
    let coverage = if active.covered_from > 0 && active.covered_from <= days.first().copied().unwrap_or(i64::MIN) {
        "complete"
    } else {
        "partial"
    };

    ForgeHeatmap {
        state: state.into(),
        login: active.login.clone(),
        fetched_at: active.fetched_at,
        coverage: coverage.into(),
        covered_from: 0,
        error,
        days: days.to_vec(),
        cells,
        counts,
    }
}

/// Collector entry point: reads `$XDG_CONFIG_HOME/tea/config.yml`, runs direct
/// HTTP with no credential redirects, writes `gitea-activity.json` (0600 atomic).
pub async fn collect_gitea(ctx: &CollectContext, days: &[i64]) -> ForgeHeatmap {
    let config_root = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| ctx.home.join(".config"));
    let tea_text = if ctx.env.skip_gitea {
        None
    } else {
        read_regular_nofollow(&config_root.join("tea/config.yml"), MAX_TEA_CONFIG_BYTES as u64)
    };
    let env = GiteaEnv {
        skip_gitea: ctx.env.skip_gitea,
        gitea_host: ctx.env.gitea_host.clone(),
        gitea_token: std::env::var("GITEA_TOKEN").ok().filter(|v| !v.is_empty()),
        gitea_login: ctx.env.gitea_login.clone(),
    };
    let config = gitea_config(tea_text.as_deref(), &env);
    let store_path = ctx.state_dir.join("gitea-activity.json");
    let store_text = read_regular_nofollow(&store_path, GITEA_MAX_BYTES as u64);
    let mut store = parse_gitea_store(store_text.as_deref(), &config.key);

    if ctx.instance != "overlay" && config.state == GiteaConfigState::Ready && gitea_refresh_due(&store, ctx.now) {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(HTTP_TIMEOUT_MS))
            .build();
        if let Ok(client) = client {
            refresh_gitea_activity(&mut store, &config, ctx.now, move |url, auth| {
                let client = client.clone();
                async move { reqwest_fetch(&client, &url, &auth).await }
            })
            .await;
            if let Ok(json) = serde_json::to_string(&store) {
                let _ = crate::util::write_private_state_file(&ctx.state_dir, "gitea-activity.json", &json);
            }
        }
    }

    gitea_snapshot(&store, &config, ctx.now, days, activity_cell_index)
}

async fn reqwest_fetch(client: &reqwest::Client, url: &str, auth: &str) -> Result<GiteaHttpResponse, String> {
    let mut resp = client
        .get(url)
        .header("Authorization", auth)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| "fetch failed".to_owned())?;
    let status = resp.status().as_u16();
    // Never follow redirects (reqwest Policy::none returns 3xx as a response; treat 3xx as fetch failed)
    if (300..400).contains(&status) {
        return Err("fetch failed".to_owned());
    }
    if !(200..300).contains(&status) {
        return Ok(GiteaHttpResponse { status, body: Vec::new() });
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| "fetch failed".to_owned())? {
        if body.len().saturating_add(chunk.len()) > GITEA_MAX_BYTES {
            // Return oversized sentinel so call_api emits "response too large"
            body.resize(GITEA_MAX_BYTES + 1, 0);
            return Ok(GiteaHttpResponse { status, body });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(GiteaHttpResponse { status, body })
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

// ---------------------------------------------------------------- Pure-Rust SHA-256 (FIPS 180-4)

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9 + 63) & !63);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

// ---------------------------------------------------------------- YAML subset parser for tea/config.yml

const MAX_YAML_DEPTH: usize = 32;

/// Clean YAML 1.2 subset parser supporting block mappings/sequences, flow
/// mappings/sequences, quoted/unquoted scalars, booleans, numbers, null, and
/// comments — enough for any `tea/config.yml` and strict on syntax errors and
/// nesting depth.
fn parse_yaml_subset(input: &str) -> Result<serde_json::Value, &'static str> {
    let lines: Vec<(usize, String)> = input
        .lines()
        .filter_map(|raw| {
            let stripped = strip_yaml_comment(raw);
            let trimmed = stripped.trim();
            if trimmed.is_empty() || trimmed == "---" || trimmed == "..." {
                return None;
            }
            let indent = raw.bytes().take_while(|&b| b == b' ').count();
            if raw.bytes().take_while(|&b| b == b' ' || b == b'\t').any(|b| b == b'\t') {
                // Keep tabs out of indentation
                return Some((usize::MAX, trimmed.to_owned()));
            }
            Some((indent, stripped.get(indent..).unwrap_or("").trim_end().to_owned()))
        })
        .collect();

    if lines.iter().any(|(ind, _)| *ind == usize::MAX) {
        return Err("tab indentation");
    }
    if lines.is_empty() {
        return Ok(serde_json::Value::Null);
    }
    // Single-line or multi-line flow root?
    let first = &lines[0].1;
    if first.starts_with('[') || first.starts_with('{') {
        let joined: String = lines.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join(" ");
        let mut p = FlowParser::new(&joined);
        let val = p.parse_value(0)?;
        p.skip_ws();
        if !p.is_eof() {
            return Err("trailing characters");
        }
        return Ok(val);
    }

    let mut idx = 0;
    let base_indent = lines[0].0;
    parse_block(&lines, &mut idx, base_indent, 0)
}

fn strip_yaml_comment(line: &str) -> String {
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut prev_space = true;
    for (i, ch) in line.char_indices() {
        if escape {
            escape = false;
            prev_space = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_double = false;
            }
            prev_space = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            prev_space = false;
            continue;
        }
        match ch {
            '"' => {
                in_double = true;
                prev_space = false;
            }
            '\'' => {
                in_single = true;
                prev_space = false;
            }
            '#' if prev_space => return line[..i].to_owned(),
            _ => prev_space = ch.is_whitespace(),
        }
    }
    line.to_owned()
}

fn parse_block(
    lines: &[(usize, String)],
    idx: &mut usize,
    min_indent: usize,
    depth: usize,
) -> Result<serde_json::Value, &'static str> {
    if depth > MAX_YAML_DEPTH {
        return Err("yaml nesting too deep");
    }
    if *idx >= lines.len() || lines[*idx].0 < min_indent {
        return Ok(serde_json::Value::Null);
    }
    let indent = lines[*idx].0;
    if is_seq_line(&lines[*idx].1) {
        let mut arr = Vec::new();
        while *idx < lines.len() && lines[*idx].0 == indent && is_seq_line(&lines[*idx].1) {
            let rest = lines[*idx].1.strip_prefix('-').unwrap_or("").trim_start();
            let item_col = indent + 2;
            *idx += 1;
            if rest.is_empty() {
                if *idx < lines.len() && lines[*idx].0 > indent {
                    arr.push(parse_block(lines, idx, lines[*idx].0, depth + 1)?);
                } else {
                    arr.push(serde_json::Value::Null);
                }
            } else if let Some((k, v)) = split_yaml_mapping(rest) {
                let mut map = serde_json::Map::new();
                insert_map_entry(&mut map, k, v, lines, idx, item_col, depth + 1)?;
                while *idx < lines.len() && lines[*idx].0 >= item_col && !is_seq_line(&lines[*idx].1) {
                    let sub_indent = lines[*idx].0;
                    if sub_indent != item_col {
                        return Err("bad indentation in sequence mapping");
                    }
                    let line = lines[*idx].1.clone();
                    let Some((sk, sv)) = split_yaml_mapping(&line) else {
                        return Err("expected mapping key");
                    };
                    *idx += 1;
                    insert_map_entry(&mut map, sk, sv, lines, idx, sub_indent, depth + 1)?;
                }
                arr.push(serde_json::Value::Object(map));
            } else {
                arr.push(parse_inline_value(rest, depth + 1)?);
            }
        }
        Ok(serde_json::Value::Array(arr))
    } else if split_yaml_mapping(&lines[*idx].1).is_some() {
        let mut map = serde_json::Map::new();
        while *idx < lines.len() && lines[*idx].0 == indent {
            let line = lines[*idx].1.clone();
            if is_seq_line(&line) {
                return Err("unexpected sequence item");
            }
            let Some((k, v)) = split_yaml_mapping(&line) else {
                return Err("expected mapping key");
            };
            *idx += 1;
            insert_map_entry(&mut map, k, v, lines, idx, indent, depth + 1)?;
        }
        Ok(serde_json::Value::Object(map))
    } else {
        let line = lines[*idx].1.clone();
        *idx += 1;
        parse_inline_value(&line, depth + 1)
    }
}

fn is_seq_line(s: &str) -> bool {
    s == "-" || s.starts_with("- ")
}

fn insert_map_entry(
    map: &mut serde_json::Map<String, serde_json::Value>,
    raw_key: &str,
    raw_val: &str,
    lines: &[(usize, String)],
    idx: &mut usize,
    key_indent: usize,
    depth: usize,
) -> Result<(), &'static str> {
    if depth > MAX_YAML_DEPTH {
        return Err("yaml nesting too deep");
    }
    let key = parse_yaml_key(raw_key)?;
    let val = if raw_val.is_empty() {
        if *idx < lines.len()
            && (lines[*idx].0 > key_indent || (lines[*idx].0 == key_indent && is_seq_line(&lines[*idx].1)))
        {
            parse_block(lines, idx, lines[*idx].0, depth + 1)?
        } else {
            serde_json::Value::Null
        }
    } else {
        parse_inline_value(raw_val, depth + 1)?
    };
    map.insert(key, val);
    Ok(())
}

/// Split `key: value` on the first unquoted colon followed by whitespace or EOL.
fn split_yaml_mapping(s: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let bytes = s.as_bytes();
    for (i, ch) in s.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        if in_double {
            if ch == '\\' { escape = true; } else if ch == '"' { in_double = false; }
            continue;
        }
        if in_single {
            if ch == '\'' { in_single = false; }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            ':' => {
                let next = bytes.get(i + 1).copied();
                if next.is_none() || matches!(next, Some(b' ' | b'\t')) {
                    let k = s[..i].trim();
                    let v = s[i + 1..].trim();
                    if !k.is_empty() {
                        return Some((k, v));
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_yaml_key(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        match parse_inline_value(trimmed, 0)? {
            serde_json::Value::String(s) => Ok(s),
            _ => Err("invalid key"),
        }
    } else if trimmed.starts_with('[') || trimmed.starts_with('{') {
        Err("complex key unsupported")
    } else {
        Ok(trimmed.to_owned())
    }
}

fn parse_inline_value(raw: &str, depth: usize) -> Result<serde_json::Value, &'static str> {
    if depth > MAX_YAML_DEPTH {
        return Err("yaml nesting too deep");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(serde_json::Value::Null);
    }
    if trimmed.starts_with('[') || trimmed.starts_with('{') || trimmed.starts_with('"') || trimmed.starts_with('\'') {
        let mut p = FlowParser::new(trimmed);
        let val = p.parse_value(depth)?;
        p.skip_ws();
        if !p.is_eof() {
            return Err("trailing tokens");
        }
        return Ok(val);
    }
    Ok(parse_plain_scalar(trimmed))
}

fn parse_plain_scalar(s: &str) -> serde_json::Value {
    match s {
        "true" | "True" | "TRUE" => serde_json::Value::Bool(true),
        "false" | "False" | "FALSE" => serde_json::Value::Bool(false),
        "null" | "Null" | "NULL" | "~" => serde_json::Value::Null,
        _ => {
            if let Ok(i) = s.parse::<i64>() {
                serde_json::Value::Number(i.into())
            } else if let Ok(f) = s.parse::<f64>()
                && f.is_finite()
                && let Some(n) = serde_json::Number::from_f64(f)
            {
                serde_json::Value::Number(n)
            } else {
                serde_json::Value::String(s.to_owned())
            }
        }
    }
}

struct FlowParser<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> FlowParser<'a> {
    fn new(s: &'a str) -> Self {
        Self { s, pos: 0 }
    }
    fn rest(&self) -> &'a str {
        &self.s[self.pos..]
    }
    fn is_eof(&self) -> bool {
        self.pos >= self.s.len()
    }
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }
    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.bump();
            } else {
                break;
            }
        }
    }
    fn parse_value(&mut self, depth: usize) -> Result<serde_json::Value, &'static str> {
        if depth > MAX_YAML_DEPTH {
            return Err("yaml nesting too deep");
        }
        self.skip_ws();
        match self.peek() {
            Some('[') => self.parse_seq(depth + 1),
            Some('{') => self.parse_map(depth + 1),
            Some('"') => Ok(serde_json::Value::String(self.parse_double_quoted()?)),
            Some('\'') => Ok(serde_json::Value::String(self.parse_single_quoted()?)),
            Some(_) => self.parse_flow_plain(),
            None => Err("unexpected eof"),
        }
    }
    fn parse_seq(&mut self, depth: usize) -> Result<serde_json::Value, &'static str> {
        if depth > MAX_YAML_DEPTH {
            return Err("yaml nesting too deep");
        }
        self.bump(); // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(']') {
                self.bump();
                return Ok(serde_json::Value::Array(items));
            }
            if self.is_eof() {
                return Err("unclosed [");
            }
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some(']') => {
                    self.bump();
                    return Ok(serde_json::Value::Array(items));
                }
                _ => return Err("expected , or ]"),
            }
        }
    }
    fn parse_map(&mut self, depth: usize) -> Result<serde_json::Value, &'static str> {
        if depth > MAX_YAML_DEPTH {
            return Err("yaml nesting too deep");
        }
        self.bump(); // '{'
        let mut map = serde_json::Map::new();
        loop {
            self.skip_ws();
            if self.peek() == Some('}') {
                self.bump();
                return Ok(serde_json::Value::Object(map));
            }
            if self.is_eof() {
                return Err("unclosed {");
            }
            let key = match self.peek() {
                Some('"') => self.parse_double_quoted()?,
                Some('\'') => self.parse_single_quoted()?,
                _ => {
                    let start = self.pos;
                    while let Some(c) = self.peek() {
                        if matches!(c, ':' | ',' | '}' | ']' | '[' | '{') {
                            break;
                        }
                        self.bump();
                    }
                    let k = self.s[start..self.pos].trim();
                    if k.is_empty() {
                        return Err("empty flow key");
                    }
                    k.to_owned()
                }
            };
            self.skip_ws();
            if self.bump() != Some(':') {
                return Err("expected : in flow map");
            }
            let val = self.parse_value(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some('}') => {
                    self.bump();
                    return Ok(serde_json::Value::Object(map));
                }
                _ => return Err("expected , or }"),
            }
        }
    }
    fn parse_double_quoted(&mut self) -> Result<String, &'static str> {
        self.bump(); // '"'
        let mut out = String::new();
        while let Some(c) = self.bump() {
            match c {
                '"' => return Ok(out),
                '\\' => match self.bump() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('/') => out.push('/'),
                    Some(other) => out.push(other),
                    None => return Err("unterminated escape"),
                },
                other => out.push(other),
            }
        }
        Err("unclosed double quote")
    }
    fn parse_single_quoted(&mut self) -> Result<String, &'static str> {
        self.bump(); // '\''
        let mut out = String::new();
        while let Some(c) = self.bump() {
            if c == '\'' {
                if self.peek() == Some('\'') {
                    self.bump();
                    out.push('\'');
                } else {
                    return Ok(out);
                }
            } else {
                out.push(c);
            }
        }
        Err("unclosed single quote")
    }
    fn parse_flow_plain(&mut self) -> Result<serde_json::Value, &'static str> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if matches!(c, ',' | ']' | '}') {
                break;
            }
            if matches!(c, '[' | '{') {
                return Err("unexpected opener in scalar");
            }
            self.bump();
        }
        let raw = self.s[start..self.pos].trim();
        if raw.is_empty() {
            return Err("empty scalar");
        }
        Ok(parse_plain_scalar(raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use chrono::{Local, SecondsFormat, TimeZone, Utc};
    use crate::data::heatmap::{activity_cell_index, day_starts};

    const TEA_YAML: &str = "\
logins:
  - name: work
    url: https://git.example/Team
    token: test-token
    default: true
  - name: personal
    url: http://git.example:3000
    token: other-test-token
";

    fn test_now() -> i64 {
        Local.with_ymd_and_hms(2026, 9, 15, 12, 0, 0).earliest().unwrap().timestamp_millis()
    }

    fn iso(ts_ms: i64) -> String {
        DateTime::<Utc>::from_timestamp_millis(ts_ms)
            .unwrap()
            .to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    fn activity(id: u64, op: &str, ts: i64, actor: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "op_type": op,
            "created": iso(ts),
            "act_user": { "login": actor },
            "repo": { "full_name": "demo/project", "private": true },
            "content": "PRIVATE COMMIT TEXT",
            "comment": { "body": "PRIVATE ISSUE TEXT" }
        })
    }

    fn default_cfg() -> GiteaConfig {
        gitea_config(Some(TEA_YAML), &GiteaEnv::default())
    }

    fn mock_fetcher(
        pages: BTreeMap<u32, Vec<serde_json::Value>>,
        requests: Arc<Mutex<Vec<String>>>,
    ) -> impl Fn(String, String) -> std::pin::Pin<Box<dyn Future<Output = Result<GiteaHttpResponse, String>> + Send>> {
        move |url: String, auth: String| {
            let pages = pages.clone();
            let requests = requests.clone();
            Box::pin(async move {
                requests.lock().unwrap().push(url.clone());
                assert!(url.starts_with("https://git.example/Team/api/v1/"), "unexpected url {url}");
                assert_eq!(auth, "token test-token");
                if url.ends_with("/user") {
                    let body = serde_json::json!({ "login": "demo", "email": "private@example.test" })
                        .to_string()
                        .into_bytes();
                    return Ok(GiteaHttpResponse { status: 200, body });
                }
                let parsed = reqwest::Url::parse(&url).unwrap();
                let mut only_by = false;
                let mut page = 1u32;
                for (k, v) in parsed.query_pairs() {
                    if k == "only-performed-by" && v == "true" {
                        only_by = true;
                    }
                    if k == "page" {
                        page = v.parse().unwrap_or(1);
                    }
                }
                assert!(only_by);
                let rows = pages.get(&page).cloned().unwrap_or_default();
                let body = serde_json::Value::Array(rows).to_string().into_bytes();
                Ok(GiteaHttpResponse { status: 200, body })
            })
        }
    }

    #[test]
    fn sha256_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn configuration_and_base_url_validation() {
        assert_eq!(default_cfg().url, "https://git.example/Team");
        assert_eq!(
            gitea_config(Some(TEA_YAML), &GiteaEnv { gitea_login: Some("personal".into()), ..Default::default() }).url,
            "http://git.example:3000"
        );
        assert_eq!(
            gitea_config(
                Some(r#"logins: [{name: only, url: "http://[::1]:3000/base/", token: token}]"#),
                &GiteaEnv::default()
            )
            .url,
            "http://[::1]:3000/base"
        );
        assert_eq!(
            gitea_config(Some(&TEA_YAML.replace("default: true", "default: false")), &GiteaEnv::default()).state,
            GiteaConfigState::Configuration
        );
        assert_eq!(
            gitea_config(Some(TEA_YAML), &GiteaEnv { gitea_login: Some("unknown".into()), ..Default::default() }).state,
            GiteaConfigState::Configuration
        );
        assert_eq!(gitea_config(None, &GiteaEnv::default()).state, GiteaConfigState::Missing);
        assert_eq!(gitea_config(Some("[broken"), &GiteaEnv::default()).state, GiteaConfigState::Configuration);
        assert_eq!(
            gitea_config(Some(TEA_YAML), &GiteaEnv { skip_gitea: true, ..Default::default() }).state,
            GiteaConfigState::Disabled
        );

        assert_eq!(gitea_base_url("git.example/CaseSensitive/"), "https://git.example/CaseSensitive");
        for bad in [
            "ftp://git.example",
            "https://user:secret@git.example",
            "http://git.example?token=x",
            "http://git.example#x",
            "https://git.example\\@evil.test",
            "https://git.example\n",
        ] {
            assert_eq!(gitea_base_url(bad), "", "should reject {bad:?}");
        }

        // Scoped explicit credentials & key isolation
        assert_eq!(
            gitea_config(Some(TEA_YAML), &GiteaEnv { gitea_token: Some("override".into()), ..Default::default() }).state,
            GiteaConfigState::Configuration
        );
        assert_eq!(
            gitea_config(
                Some(TEA_YAML),
                &GiteaEnv { gitea_host: Some("http://elsewhere.test".into()), gitea_login: Some("work".into()), ..Default::default() }
            )
            .state,
            GiteaConfigState::Configuration
        );
        assert_eq!(
            gitea_config(Some(TEA_YAML), &GiteaEnv { gitea_host: Some("http://git.example:3000".into()), ..Default::default() }).token,
            "other-test-token"
        );
        let explicit = gitea_config(
            None,
            &GiteaEnv { gitea_host: Some("https://forge.example".into()), gitea_token: Some("new-token".into()), ..Default::default() },
        );
        assert_eq!(explicit.state, GiteaConfigState::Ready);
        assert_ne!(explicit.key, default_cfg().key);
        let rotated = gitea_config(Some(&TEA_YAML.replace("test-token", "rotated-token")), &GiteaEnv::default());
        assert_ne!(rotated.key, default_cfg().key);

        // Deeply nested flow & block YAML must never overflow the stack
        let deep_seq = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
        let deep_seq_cfg = gitea_config(Some(&deep_seq), &GiteaEnv::default());
        assert_eq!(deep_seq_cfg.state, GiteaConfigState::Configuration);
        assert_eq!(deep_seq_cfg.error, "cannot read tea config");

        let deep_map = format!("{}{}", "{a:".repeat(5000), "}".repeat(5000));
        assert_eq!(gitea_config(Some(&deep_map), &GiteaEnv::default()).state, GiteaConfigState::Configuration);

        let mut deep_block = String::new();
        for i in 0..200 {
            deep_block.push_str(&" ".repeat(i * 2));
            deep_block.push_str(&format!("k{i}:\n"));
        }
        assert_eq!(gitea_config(Some(&deep_block), &GiteaEnv::default()).state, GiteaConfigState::Configuration);
    }

    #[tokio::test]
    async fn activity_filtering_paging_reconcile_backoff_and_security() {
        let now = test_now();
        let days = day_starts(now, 7);
        let cfg = default_cfg();

        // Test 47: only user's events, strip payloads/credentials
        let mut store = empty_gitea_store(&cfg.key);
        let mut pages = BTreeMap::new();
        pages.insert(
            1,
            vec![
                activity(9, "commit_repo", now - 3_600_000, "demo"),
                activity(8, "create_pull_request", now - 3_600_000, "demo"),
                activity(7, "comment_issue", now - 1, "someone-else"),
                activity(6, "mirror_sync_push", now - 3_600_000, "demo"),
                activity(5, "unknown", now - 3_600_000, "demo"),
            ],
        );
        let reqs = Arc::new(Mutex::new(Vec::new()));
        refresh_gitea_activity(&mut store, &cfg, now, mock_fetcher(pages, reqs)).await;
        assert_eq!(store.events.len(), 2);
        assert_eq!(store.events["9"].1, "push");
        assert_eq!(store.events["8"].1, "pr");
        assert!(store.walk.is_none());
        let snap = gitea_snapshot(&store, &cfg, now, &days, activity_cell_index);
        assert_eq!(snap.state, "ok");
        assert_eq!(snap.coverage, "complete");
        assert_eq!(snap.counts["push"], WeekCount { week: 1, today: Some(1) });
        assert_eq!(snap.cells.iter().map(|c| c.total).sum::<u32>(), 2);
        let dumped = format!("{}{}", serde_json::to_string(&store).unwrap(), serde_json::to_string(&snap).unwrap());
        for secret in [&cfg.token, &cfg.url, "PRIVATE", "private@example.test", "someone-else"] {
            assert!(!dumped.contains(secret), "leaked {secret}");
        }

        // Test 48: event kind mapping
        assert_eq!(gitea_event_kind(Some("approve_pull_request")), "review");
        assert_eq!(gitea_event_kind(Some("comment_pull")), "comment");
        assert_eq!(gitea_event_kind(Some("reopen_issue")), "issue");
        assert_eq!(gitea_event_kind(Some("publish_release")), "other");

        // Test 49: short pages continue, dedupe, resume across ticks
        let mut pstore = empty_gitea_store(&cfg.key);
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let mut pmap = BTreeMap::new();
        pmap.insert(1, vec![activity(3, "commit_repo", now - 3_600_000, "demo"), activity(2, "commit_repo", now - 3_600_000, "demo")]);
        pmap.insert(2, vec![activity(2, "commit_repo", now - 3_600_000, "demo"), activity(1, "commit_repo", now - 3_600_000, "demo")]);
        pmap.insert(3, vec![]);
        refresh_gitea_activity(&mut pstore, &cfg, now, mock_fetcher(pmap.clone(), reqs.clone())).await;
        assert_eq!(pstore.walk.as_ref().unwrap().page, 3);
        assert_eq!(pstore.head, "");
        assert!(!gitea_refresh_due(&pstore, now + 59_999));
        assert!(gitea_refresh_due(&pstore, now + 60_000));
        let mut resumed = parse_gitea_store(Some(&serde_json::to_string(&pstore).unwrap()), &cfg.key);
        refresh_gitea_activity(&mut resumed, &cfg, now + 60_000, mock_fetcher(pmap, reqs.clone())).await;
        assert!(resumed.walk.is_none());
        assert_eq!(resumed.head, "3");
        assert_eq!(resumed.events.len(), 3);
        assert_eq!(reqs.lock().unwrap().len(), 4);
        assert!(!gitea_refresh_due(&resumed, now + 359_999));
        assert!(gitea_refresh_due(&resumed, now + 360_000));
        let mut pmap2 = BTreeMap::new();
        pmap2.insert(1, vec![activity(4, "commit_repo", now - 3_600_000, "demo"), activity(3, "commit_repo", now - 3_600_000, "demo")]);
        refresh_gitea_activity(&mut resumed, &cfg, now + 360_000, mock_fetcher(pmap2, Arc::new(Mutex::new(Vec::new())))).await;
        assert_eq!(resumed.head, "4");
        assert!(resumed.walk.is_none());
        assert_eq!(resumed.events.len(), 4);

        // Test 50: reconcile after 6h stops at oldest boundary
        let mut rstore = empty_gitea_store(&cfg.key);
        let mut p1 = BTreeMap::new();
        p1.insert(1, vec![activity(1, "commit_repo", now - 3_600_000, "demo")]);
        refresh_gitea_activity(&mut rstore, &cfg, now, mock_fetcher(p1, Arc::new(Mutex::new(Vec::new())))).await;
        let mut p2 = BTreeMap::new();
        p2.insert(1, vec![activity(2, "commit_repo", now - 3_600_000, "demo"), activity(1, "commit_repo", now - 3_600_000, "demo")]);
        p2.insert(2, vec![activity(0, "commit_repo", now - 8 * 86_400_000, "demo")]);
        refresh_gitea_activity(&mut rstore, &cfg, now + 6 * 3_600_000, mock_fetcher(p2, Arc::new(Mutex::new(Vec::new())))).await;
        assert!(rstore.walk.is_none());
        assert_eq!(rstore.reconciled_at, now + 6 * 3_600_000);
        assert!(!rstore.events.contains_key("0"));

        // Test 51: backoff & stale retention
        let mut fstore = empty_gitea_store(&cfg.key);
        let mut p = BTreeMap::new();
        p.insert(1, vec![activity(1, "commit_repo", now - 3_600_000, "demo")]);
        refresh_gitea_activity(&mut fstore, &cfg, now, mock_fetcher(p, Arc::new(Mutex::new(Vec::new())))).await;
        refresh_gitea_activity(&mut fstore, &cfg, now + 5 * 60_000, |_, _| async { Err("secret token in transport".into()) }).await;
        assert_eq!(fstore.error, "fetch failed");
        assert_eq!(fstore.walk.as_ref().unwrap().page, 1);
        assert!(gitea_refresh_due(&fstore, now + 6 * 60_000));
        assert_eq!(gitea_snapshot(&fstore, &cfg, now + 5 * 60_000, &days, activity_cell_index).state, "ok");
        refresh_gitea_activity(&mut fstore, &cfg, now + 16 * 60_000, |_, _| async { Err("fail".into()) }).await;
        assert!(!gitea_refresh_due(&fstore, now + 17 * 60_000));
        assert_eq!(gitea_snapshot(&fstore, &cfg, now + 16 * 60_000, &days, activity_cell_index).state, "stale");
        assert_eq!(fstore.events.len(), 1);

        // Test 52: revoked access / key change / logout
        assert!(parse_gitea_store(Some(&serde_json::to_string(&fstore).unwrap()), "another-key").events.is_empty());
        assert_eq!(
            gitea_snapshot(&fstore, &gitea_config(None, &GiteaEnv::default()), now, &days, activity_cell_index).counts["push"].week,
            0
        );
        refresh_gitea_activity(&mut fstore, &cfg, now + 300_000, |_, _| async {
            Ok(GiteaHttpResponse { status: 401, body: b"private server error".to_vec() })
        })
        .await;
        assert_eq!(fstore.error, "authentication failed");
        assert_eq!(fstore.login, "");
        assert!(fstore.events.is_empty());
        assert_eq!(gitea_snapshot(&fstore, &cfg, now, &days, activity_cell_index).state, "unauthenticated");

        // Test 53: corrupt / oversized responses & corrupt store
        for body in [br#"{"bad":true}"#.to_vec(), b"not JSON".to_vec(), vec![b'x'; GITEA_MAX_BYTES + 1]] {
            let mut s = empty_gitea_store(&cfg.key);
            refresh_gitea_activity(&mut s, &cfg, now, move |_, _| {
                let body = body.clone();
                async move { Ok(GiteaHttpResponse { status: 200, body }) }
            })
            .await;
            assert!(matches!(s.error.as_str(), "invalid response" | "response too large"));
            assert!(s.events.is_empty());
        }
        assert_eq!(parse_gitea_store(Some("{broken"), &cfg.key), empty_gitea_store(&cfg.key));
        let dirty_json = serde_json::json!({
            "key": cfg.key,
            "events": { "1": [null, "push", "demo/repo"], "2": [now, "wrong", "demo/repo"] },
            "error": "TOKEN"
        })
        .to_string();
        let cleaned = parse_gitea_store(Some(&dirty_json), &cfg.key);
        assert_eq!(cleaned.error, "");
        assert!(cleaned.events.is_empty());

        // Test 54: future rows ignored & day rollover without refetching
        let mut dstore = empty_gitea_store(&cfg.key);
        let mut dp = BTreeMap::new();
        dp.insert(
            1,
            vec![
                activity(3, "commit_repo", now + 1, "demo"),
                activity(2, "commit_repo", now - 3_600_000, "demo"),
                activity(1, "commit_repo", now - 86_400_000, "demo"),
            ],
        );
        refresh_gitea_activity(&mut dstore, &cfg, now, mock_fetcher(dp, Arc::new(Mutex::new(Vec::new())))).await;
        assert_eq!(gitea_snapshot(&dstore, &cfg, now, &days, activity_cell_index).counts["push"], WeekCount { week: 2, today: Some(1) });
        let next_days = day_starts(now + 86_400_000, 7);
        assert_eq!(
            gitea_snapshot(&dstore, &cfg, now + 86_400_000, &next_days, activity_cell_index).counts["push"],
            WeekCount { week: 2, today: Some(0) }
        );

        // Test 55: disabled/missing makes no request & exposes no previous login
        let mut prev_s = empty_gitea_store(&cfg.key);
        prev_s.login = "previous-account".into();
        for c in [
            gitea_config(None, &GiteaEnv::default()),
            gitea_config(Some(TEA_YAML), &GiteaEnv { skip_gitea: true, ..Default::default() }),
        ] {
            refresh_gitea_activity(&mut prev_s, &c, now, |_, _| async { panic!("must not fetch") }).await;
            let sn = gitea_snapshot(&prev_s, &c, now, &days, activity_cell_index);
            assert_eq!(sn.login, "");
            assert_eq!(prev_s.attempted_at, 0);
        }

        // Test 56: 6000-row cap sets coverage partial when rows discarded
        let mut cap_store = empty_gitea_store(&cfg.key);
        cap_store.login = "demo".into();
        cap_store.login_checked_at = now;
        cap_store.head = "6000".into();
        cap_store.covered_from = now - 7 * 86_400_000;
        cap_store.reconciled_at = now;
        for id in 1..=6000u64 {
            cap_store.events.insert(id.to_string(), (now - 86_400_000 + id as i64, "push".into(), "demo/project".into()));
        }
        let mut cp = BTreeMap::new();
        cp.insert(1, vec![activity(6001, "commit_repo", now - 3_600_000, "demo"), activity(6000, "commit_repo", now - 3_600_000, "demo")]);
        refresh_gitea_activity(&mut cap_store, &cfg, now, mock_fetcher(cp, Arc::new(Mutex::new(Vec::new())))).await;
        assert_eq!(cap_store.events.len(), 6000);
        assert!(!cap_store.events.contains_key("1"));
        assert_eq!(gitea_snapshot(&cap_store, &cfg, now, &days, activity_cell_index).coverage, "partial");
    }
}
