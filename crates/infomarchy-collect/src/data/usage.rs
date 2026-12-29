//! USAGE & LIMITS (`agentsUsage()`, `normalizeUsage()`, `normalizeUsageLimit()`,
//! `usageModelBreakdown()`, `alignDailyTokens()`, `grokSessionUsage()`,
//! `opencodeUsageFromRows()`, and 5h/7d forecast math).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use indexmap::IndexMap;
use infomarchy_core::redact::ui_string;
use infomarchy_core::usage::{
    ModelShare, ProviderUsage, RecentDay, TokenUsage, UsageLimit, UsageLimits, UsageValue,
};
use serde_json::{Map, Value};

use crate::context::CollectContext;
use crate::data::heatmap;
use crate::data::history::{
    self, clean_session_id, file_sig, is_real_dir, json_f64, ls_names, parse_iso_ms,
    parse_json_bounded_depth, read_regular_file_limited, sqlite_sig, use_process_env, FileSig,
    SqliteSig,
};
use crate::data::history::grok::grok_base_dir;
use crate::data::history::opencode::{opencode_db_path, read_usage_rows, OpencodeUsageRow};
use crate::data::pricing::{self, ModelRate};

/// In-memory `(mtime, len, inode)` cache for usage files, OpenCode DB, and Grok
/// session summaries so unchanged 3s ticks skip ~75 ms of redundant parsing/SQLite.
#[derive(Default)]
struct UsageCache {
    files: HashMap<PathBuf, (FileSig, Value)>,
    opencode_rows: HashMap<PathBuf, (SqliteSig, Vec<OpencodeUsageRow>)>,
    grok_summaries: HashMap<PathBuf, (FileSig, Option<i64>, String)>,
}

static USAGE_CACHE: LazyLock<Mutex<UsageCache>> = LazyLock::new(|| Mutex::new(UsageCache::default()));

/// Return the first key in `keys` present in `obj` with a non-null JSON value.
fn first_non_null<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .find_map(|k| obj.get(*k).filter(|v| !v.is_null()))
}

/// Higher than TS's 16-file alphabetical cutoff so active providers past `m`
/// (e.g. `ollama`, `opencode`, `qwen`, `zai`) are never silently dropped, while
/// still bounding total disk work.
const MAX_USAGE_FILES: usize = 64;
const MAX_USAGE_FILE_BYTES: usize = 512 * 1024;
const MAX_COLLECTION_ITEMS: usize = 256;

const FIVE_HOURS_MS: f64 = 5.0 * 3_600_000.0;
const SEVEN_DAYS_MS: f64 = 7.0 * 86_400_000.0;

// ---------------------------------------------------------------------------
// Forecast math (`ai-ops.ts`: usageWindowMs / forecastPercent / limitForecast)
// ---------------------------------------------------------------------------

/// Duration of a rate-limit window inferred from its label (`usageWindowMs`).
pub fn usage_window_ms(label: &str) -> f64 {
    let lower = label.to_ascii_lowercase();
    if lower.contains("week") || lower.contains("7-day") {
        SEVEN_DAYS_MS
    } else if lower.contains("session") || lower.contains("5-hour") {
        FIVE_HOURS_MS
    } else {
        0.0
    }
}

/// Linear burn projection (`forecastPercent`): returns `None` while the window
/// is young (`elapsed < 3%` of window) or inputs are malformed/negative.
pub fn forecast_percent(used: f64, remaining_ms: f64, window_ms: f64) -> Option<f64> {
    if !used.is_finite()
        || !remaining_ms.is_finite()
        || !window_ms.is_finite()
        || used < 0.0
        || remaining_ms < 0.0
        || window_ms <= 0.0
    {
        return None;
    }
    let elapsed = window_ms - remaining_ms;
    if !elapsed.is_finite() || elapsed < 0.03 * window_ms {
        return None;
    }
    Some((used * window_ms / elapsed).max(0.0))
}

/// Project a rate-limit window at reset time (`limitForecast`).
pub fn limit_forecast(
    label: &str,
    title: &str,
    percent: f64,
    resets_at: &str,
    stamp: i64,
) -> Option<f64> {
    let key = if !label.is_empty() { label } else { title };
    let duration = usage_window_ms(key);
    if duration <= 0.0 {
        return None;
    }
    let reset_ms = parse_iso_ms(resets_at)?;
    let remaining = (reset_ms - stamp) as f64;
    forecast_percent(percent, remaining, duration)
}

/// Linear forecast of a limit's used fraction at reset time (explicit window bounds).
pub fn forecast(percent: f64, window_start_ms: i64, resets_at_ms: i64, now: i64) -> Option<f64> {
    let elapsed = (now - window_start_ms) as f64;
    let total = (resets_at_ms - window_start_ms) as f64;
    (elapsed > 0.0 && total > 0.0 && now < resets_at_ms).then(|| percent * total / elapsed)
}

// ---------------------------------------------------------------------------
// Normalization helpers (`collector.ts`)
// ---------------------------------------------------------------------------

fn count_u64(v: Option<&Value>) -> u64 {
    json_f64(v)
        .filter(|&n| n >= 0.0)
        .map(|n| n as u64)
        .unwrap_or(0)
}

fn token_usage_of(v: &Value) -> TokenUsage {
    if let Some(obj) = v.as_object() {
        TokenUsage {
            input_tokens: count_u64(obj.get("inputTokens")),
            output_tokens: count_u64(obj.get("outputTokens")),
            cache_read_input_tokens: count_u64(obj.get("cacheReadInputTokens")),
            cache_creation_input_tokens: count_u64(obj.get("cacheCreationInputTokens")),
        }
    } else if let Some(n) = json_f64(Some(v)).filter(|&x| x >= 0.0) {
        TokenUsage { input_tokens: n as u64, ..Default::default() }
    } else {
        TokenUsage::default()
    }
}

/// Normalize one rate-limit object (`normalizeUsageLimit`).
pub fn normalize_usage_limit(limit: &Value, stamp: i64) -> Option<UsageLimit> {
    let obj = limit.as_object()?;
    let label_raw = first_non_null(obj, &["label", "title"])
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let title_raw = first_non_null(obj, &["title", "label"])
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let label = ui_string(label_raw, 64);
    let title = ui_string(title_raw, 64);
    let percent = json_f64(obj.get("percent"))
        .map(|p| p.clamp(0.0, 10.0))
        .unwrap_or(0.0);
    let resets_at = ui_string(obj.get("resetsAt").and_then(|v| v.as_str()).unwrap_or(""), 40);
    let forecast_val = limit_forecast(&label, &title, percent, &resets_at, stamp);
    Some(UsageLimit { label, title, percent, resets_at, forecast: forecast_val })
}

/// Align `recentDays` (`[{date, messageCount|tokens|totalTokens}]`) onto the 7
/// local `day_keys` (`YYYY-MM-DD`, oldest first) (`alignDailyTokens`).
pub fn align_daily_tokens(recent_days: Option<&Value>, day_keys: &[String]) -> Vec<u64> {
    let mut by_date: HashMap<String, u64> = HashMap::new();
    if let Some(arr) = recent_days.and_then(|v| v.as_array()) {
        for entry in arr.iter().take(62) {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let date = ui_string(obj.get("date").and_then(|v| v.as_str()).unwrap_or(""), 10);
            if !is_ymd(&date) {
                continue;
            }
            let val = first_non_null(obj, &["messageCount", "tokens", "totalTokens"]);
            if let Some(n) = json_f64(val).filter(|&x| x >= 0.0) {
                by_date.insert(date, n as u64);
            }
        }
    }
    day_keys
        .iter()
        .map(|k| by_date.get(k).copied().unwrap_or(0))
        .collect()
}

fn is_ymd(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[8..10].iter().all(|c| c.is_ascii_digit())
}

/// Model-agnostic per-model breakdown (`usageModelBreakdown`): top 8 models sorted
/// by today tokens desc, lifetime tokens desc, sessions desc, id asc.
pub fn usage_model_breakdown(raw: &Value) -> Vec<ModelShare> {
    let Some(obj) = raw.as_object() else {
        return Vec::new();
    };
    let empty = Map::new();
    let today_map = obj.get("todayTokensByModel").and_then(|v| v.as_object()).unwrap_or(&empty);
    let lifetime_map = obj.get("modelUsage").and_then(|v| v.as_object()).unwrap_or(&empty);
    let sessions_map = obj.get("modelSessions").and_then(|v| v.as_object()).unwrap_or(&empty);

    let mut ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for source in [today_map, lifetime_map, sessions_map] {
        for key in source.keys().take(32) {
            let id = ui_string(key, 64);
            if !id.is_empty() && seen.insert(id.clone()) {
                ids.push(id);
            }
        }
    }

    let tokens_of = |v: Option<&Value>| -> u64 {
        let Some(val) = v else { return 0 };
        if val.is_number() || val.is_string() {
            return count_u64(Some(val));
        }
        token_usage_of(val).total()
    };

    let mut models: Vec<ModelShare> = ids
        .into_iter()
        .map(|id| {
            let today_tokens = tokens_of(today_map.get(&id));
            let lifetime_tokens = tokens_of(lifetime_map.get(&id));
            let sessions = count_u64(sessions_map.get(&id));
            ModelShare { id, today_tokens, lifetime_tokens, sessions, share: 0.0 }
        })
        .collect();

    let today_total: u64 = models.iter().map(|m| m.today_tokens).sum();
    let lifetime_total: u64 = models.iter().map(|m| m.lifetime_tokens).sum();
    for m in &mut models {
        m.share = if today_total > 0 {
            m.today_tokens as f64 / today_total as f64
        } else if lifetime_total > 0 {
            m.lifetime_tokens as f64 / lifetime_total as f64
        } else {
            0.0
        };
    }

    models.sort_by(|a, b| {
        b.today_tokens
            .cmp(&a.today_tokens)
            .then_with(|| b.lifetime_tokens.cmp(&a.lifetime_tokens))
            .then_with(|| b.sessions.cmp(&a.sessions))
            .then_with(|| a.id.cmp(&b.id))
    });
    models.truncate(8);
    models
}

/// Normalize a raw usage cache JSON object into a [`ProviderUsage`] (`normalizeUsage`).
pub fn normalize_usage(
    raw: &Value,
    day_keys: &[String],
    stamp: i64,
    table: &HashMap<String, ModelRate>,
) -> ProviderUsage {
    let empty = Map::new();
    let obj = raw.as_object().unwrap_or(&empty);

    let mut model_usage: IndexMap<String, TokenUsage> = IndexMap::new();
    if let Some(mu) = obj.get("modelUsage").and_then(|v| v.as_object()) {
        for (k, v) in mu.iter().take(32) {
            let name = ui_string(k, 64);
            if name.is_empty() {
                continue;
            }
            model_usage.insert(name, token_usage_of(v));
        }
    }

    let mut today_by_model: IndexMap<String, u64> = IndexMap::new();
    if let Some(tm) = obj.get("todayTokensByModel").and_then(|v| v.as_object()) {
        for (k, v) in tm.iter().take(64) {
            let name = ui_string(k, 64);
            let cnt = count_u64(Some(v));
            if !name.is_empty() && cnt > 0 {
                today_by_model.insert(name, cnt);
            }
        }
    }

    let mut recent_days: Vec<RecentDay> = Vec::new();
    if let Some(arr) = obj.get("recentDays").and_then(|v| v.as_array()) {
        for day in arr.iter().take(31) {
            if let Some(dobj) = day.as_object() {
                let date = ui_string(dobj.get("date").and_then(|v| v.as_str()).unwrap_or(""), 32);
                let message_count =
                    count_u64(first_non_null(dobj, &["messageCount", "tokens", "totalTokens"]));
                recent_days.push(RecentDay { date, message_count });
            } else {
                recent_days.push(RecentDay {
                    date: String::new(),
                    message_count: count_u64(Some(day)),
                });
            }
        }
    }

    let limits: Vec<UsageLimit> = obj
        .get("limits")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .take(16)
                .filter_map(|l| normalize_usage_limit(l, stamp))
                .collect()
        })
        .unwrap_or_default();

    let today_total_tokens = count_u64(obj.get("todayTotalTokens"));
    let has_token_data =
        today_total_tokens > 0 || !model_usage.is_empty() || !recent_days.is_empty();

    let lifetime = pricing::value_summary(&model_usage, table);
    let today_val = pricing::today_value_estimate(&today_by_model, &model_usage, table);
    let priced_share = if lifetime.total_tokens > 0 {
        lifetime.priced_tokens as f64 / lifetime.total_tokens as f64
    } else {
        0.0
    };

    let updated_at = json_f64(obj.get("updatedAt"))
        .filter(|&n| n >= 0.0)
        .map(|n| n as i64)
        .or_else(|| {
            obj.get("updatedAt")
                .and_then(|v| v.as_str())
                .and_then(parse_iso_ms)
        })
        .unwrap_or(0);

    let tokens = obj
        .get("tokens")
        .and_then(|v| json_f64(Some(v)))
        .filter(|&n| n >= 0.0)
        .map(|n| n as u64);

    ProviderUsage {
        name: ui_string(obj.get("name").and_then(|v| v.as_str()).unwrap_or(""), 64),
        ready: obj.get("ready").and_then(|v| v.as_bool()).unwrap_or(true),
        tier_label: ui_string(obj.get("tierLabel").and_then(|v| v.as_str()).unwrap_or(""), 32),
        has_token_data,
        models: usage_model_breakdown(raw),
        limits,
        today_prompts: count_u64(obj.get("todayPrompts")),
        today_sessions: count_u64(obj.get("todaySessions")),
        today_total_tokens,
        total_prompts: count_u64(obj.get("totalPrompts")),
        total_sessions: count_u64(obj.get("totalSessions")),
        updated_at,
        model_usage,
        recent_days,
        usage_status_text: ui_string(
            obj.get("usageStatusText").and_then(|v| v.as_str()).unwrap_or(""),
            160,
        ),
        daily_tokens: align_daily_tokens(obj.get("recentDays"), day_keys),
        value: UsageValue {
            lifetime: lifetime.value,
            today: today_val,
            priced_share,
            unpriced: lifetime.unpriced,
            totals: lifetime.totals,
        },
        tokens,
    }
}

// ---------------------------------------------------------------------------
// Grok fallback (`grokSessionUsage` + `grokUsage`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrokSessionUsage {
    pub sessions: u64,
    pub today_sessions: u64,
    pub models: Vec<String>,
    pub model_sessions: IndexMap<String, u64>,
}

/// Scan `<grok_base>/sessions/<group>/<session_id>/summary.json` (no symlinks,
/// ignoring stray files like `session_search.sqlite`).
pub fn grok_session_usage(base: &Path, today_start: i64) -> GrokSessionUsage {
    let mut out = GrokSessionUsage::default();
    let mut scanned = 0usize;
    let sessions_root = base.join("sessions");

    for dir in ls_names(&sessions_root) {
        let group = sessions_root.join(&dir);
        if !is_real_dir(&group) {
            continue;
        }
        for entry in ls_names(&group) {
            if scanned >= MAX_COLLECTION_ITEMS || clean_session_id(&entry).is_empty() {
                continue;
            }
            let session_dir = group.join(&entry);
            if !is_real_dir(&session_dir) {
                continue;
            }
            scanned += 1;
            out.sessions += 1;
            let summary_path = session_dir.join("summary.json");
            let Some(sig) = file_sig(&summary_path) else {
                continue;
            };
            let cached = {
                let cache = USAGE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                cache
                    .grok_summaries
                    .get(&summary_path)
                    .filter(|(s, _, _)| *s == sig)
                    .map(|(_, active, model)| (*active, model.clone()))
            };
            let (active, model) = match cached {
                Some(hit) => hit,
                None => {
                    let loaded = read_regular_file_limited(&summary_path, history::MAX_FILE_BYTES, 75)
                        .and_then(|txt| {
                            parse_json_bounded_depth(
                                &txt,
                                history::MAX_JSON_NODES,
                                history::MAX_JSON_DEPTH,
                            )
                        });
                    match loaded {
                        Some(summary) => {
                            let active_str = summary
                                .as_object()
                                .and_then(|o| first_non_null(o, &["last_active_at", "updated_at"]))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let parsed_active = parse_iso_ms(&ui_string(active_str, 64));
                            let parsed_model = ui_string(
                                summary
                                    .get("current_model_id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(""),
                                64,
                            );
                            let mut cache = USAGE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                            if cache.grok_summaries.len() >= 512 {
                                cache.grok_summaries.clear();
                            }
                            cache
                                .grok_summaries
                                .insert(summary_path, (sig, parsed_active, parsed_model.clone()));
                            (parsed_active, parsed_model)
                        }
                        None => {
                            // Preserve prior cached summary (old sig) on transient read failure.
                            let prev = {
                                let cache = USAGE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                                cache
                                    .grok_summaries
                                    .get(&summary_path)
                                    .map(|(_, active, model)| (*active, model.clone()))
                            };
                            let Some(hit) = prev else {
                                continue;
                            };
                            hit
                        }
                    }
                }
            };
            if let Some(ts) = active
                && ts >= today_start
            {
                out.today_sessions += 1;
            }
            if !model.is_empty()
                && (out.model_sessions.contains_key(&model) || out.model_sessions.len() < 8)
            {
                if !out.model_sessions.contains_key(&model) {
                    out.models.push(model.clone());
                }
                *out.model_sessions.entry(model).or_insert(0) += 1;
            }
        }
    }

    out
}

fn grok_usage_fallback(
    base: &Path,
    history: &history::HistoryOutput,
    day_keys: &[String],
    stamp: i64,
    table: &HashMap<String, ModelRate>,
) -> Option<ProviderUsage> {
    if !base.exists() {
        return None;
    }
    let today_start = heatmap::local_day_start(stamp);
    let gsu = grok_session_usage(base, today_start);
    let prompts = history.counts.get("grok").cloned().unwrap_or_default();
    let raw = serde_json::json!({
        "name": "Grok",
        "ready": true,
        "tierLabel": "",
        "todayPrompts": prompts.today,
        "totalPrompts": prompts.total,
        "todaySessions": gsu.today_sessions,
        "totalSessions": gsu.sessions,
        "limits": [],
        "modelSessions": gsu.model_sessions,
        "usageStatusText": "credits, not rate-limit windows \u{2014} run /usage in Grok for the balance",
    });
    Some(normalize_usage(&raw, day_keys, stamp, table))
}

// ---------------------------------------------------------------------------
// OpenCode fallback (`opencodeUsageFromRows` + `opencodeUsage`)
// ---------------------------------------------------------------------------

/// Build raw OpenCode usage payload from assistant message rows (`opencodeUsageFromRows`).
/// Key is `provider/model`; burn excludes `cache_read`; `reasoning` counts as `output`.
pub fn opencode_usage_from_rows(rows: &[OpencodeUsageRow], stamp: i64) -> Option<Value> {
    if rows.is_empty() {
        return None;
    }
    let today_from = heatmap::local_day_start(stamp);
    let mut model_usage: IndexMap<String, TokenUsage> = IndexMap::new();
    let mut model_sessions: IndexMap<String, HashSet<String>> = IndexMap::new();
    let mut today_tokens_by_model: IndexMap<String, u64> = IndexMap::new();
    let mut by_day: HashMap<String, u64> = HashMap::new();
    let mut sessions: HashSet<String> = HashSet::new();
    let mut today_sessions: HashSet<String> = HashSet::new();
    let mut days: BTreeSet<String> = BTreeSet::new();
    let mut today_prompts = 0_u64;
    let mut total_prompts = 0_u64;
    let mut today_total_tokens = 0_u64;

    for row in rows {
        let provider = ui_string(&row.provider, 48);
        let model = ui_string(&row.model, 48);
        if provider.is_empty() || model.is_empty() || row.ts <= 0 {
            continue;
        }
        let key = format!("{provider}/{model}");
        let burn = row
            .input
            .saturating_add(row.output)
            .saturating_add(row.reasoning)
            .saturating_add(row.cache_write);

        let entry = model_usage.entry(key.clone()).or_default();
        entry.input_tokens = entry.input_tokens.saturating_add(row.input);
        entry.output_tokens = entry
            .output_tokens
            .saturating_add(row.output)
            .saturating_add(row.reasoning);
        entry.cache_read_input_tokens = entry.cache_read_input_tokens.saturating_add(row.cache_read);
        entry.cache_creation_input_tokens =
            entry.cache_creation_input_tokens.saturating_add(row.cache_write);

        let session = ui_string(&row.session, 64);
        if !session.is_empty() {
            sessions.insert(session.clone());
            model_sessions.entry(key.clone()).or_default().insert(session.clone());
        }

        total_prompts += 1;
        let day = heatmap::local_day_key(row.ts);
        if !day.is_empty() {
            days.insert(day.clone());
            *by_day.entry(day).or_insert(0) += burn;
        }
        if row.ts >= today_from {
            today_prompts += 1;
            today_total_tokens = today_total_tokens.saturating_add(burn);
            *today_tokens_by_model.entry(key).or_insert(0) += burn;
            if !session.is_empty() {
                today_sessions.insert(session);
            }
        }
    }

    if total_prompts == 0 {
        return None;
    }

    let active_dates: Vec<String> = days.into_iter().collect();
    let tail_start = active_dates.len().saturating_sub(31);
    let recent_dates = &active_dates[tail_start..];
    let recent_days: Vec<Value> = recent_dates
        .iter()
        .map(|date| {
            serde_json::json!({
                "date": date,
                "tokens": by_day.get(date).copied().unwrap_or(0),
            })
        })
        .collect();
    let model_session_counts: IndexMap<String, usize> =
        model_sessions.into_iter().map(|(k, v)| (k, v.len())).collect();

    Some(serde_json::json!({
        "schemaVersion": 1,
        "id": "opencode",
        "name": "OpenCode",
        "ready": true,
        "scope": "local",
        "hasLocalStats": true,
        "hasPromptStats": true,
        "tierLabel": "",
        "usageStatusText": "",
        "limits": [],
        "updatedAt": stamp,
        "todayPrompts": today_prompts,
        "todaySessions": today_sessions.len(),
        "todayTotalTokens": today_total_tokens,
        "todayTokensByModel": today_tokens_by_model,
        "totalPrompts": total_prompts,
        "totalSessions": sessions.len(),
        "activeDays": active_dates.len(),
        "activeDates": recent_dates,
        "modelUsage": model_usage,
        "modelSessions": model_session_counts,
        "recentDays": recent_days,
    }))
}

// ---------------------------------------------------------------------------
// Top-level entry point
// ---------------------------------------------------------------------------

fn omarchy_usage_dir(ctx: &CollectContext) -> PathBuf {
    // Check sibling of state_dir first (covers isolated test homes where
    // state_dir = <home>/.local/state/infomarchy -> <home>/.local/state/omarchy/agents/usage).
    if let Some(parent) = ctx.state_dir.parent() {
        let candidate = parent.join("omarchy/agents/usage");
        if candidate.exists() {
            return candidate;
        }
    }
    if use_process_env(ctx)
        && let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.is_empty()
    {
        let candidate = PathBuf::from(xdg).join("omarchy/agents/usage");
        if candidate.exists() {
            return candidate;
        }
    }
    ctx.home.join(".local/state/omarchy/agents/usage")
}

fn is_empty_placeholder(u: &ProviderUsage) -> bool {
    !u.ready
        && u.today_total_tokens == 0
        && u.model_usage.is_empty()
        && u.limits.is_empty()
        && u.recent_days.iter().all(|d| d.message_count == 0)
}

/// Build usage for every known provider (display order preserved).
pub async fn collect_usage(
    ctx: &CollectContext,
    history: &history::HistoryOutput,
) -> UsageLimits {
    let table = pricing::load_pricing();
    let day_keys: Vec<String> = if history.usage_days.len() == 7 {
        history.usage_days.clone()
    } else {
        heatmap::day_starts(ctx.now, 7)
            .into_iter()
            .map(heatmap::local_day_key)
            .collect()
    };

    let usage_dir = omarchy_usage_dir(ctx);
    let mut out = UsageLimits::new();

    let mut files: Vec<String> = ls_names(&usage_dir)
        .into_iter()
        .filter(|n| n.ends_with(".json"))
        .collect();
    files.sort();

    for f in files.into_iter().take(MAX_USAGE_FILES) {
        let path = usage_dir.join(&f);
        let Some(sig) = file_sig(&path) else {
            continue;
        };
        let cached = {
            let cache = USAGE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            cache
                .files
                .get(&path)
                .filter(|(s, _)| *s == sig)
                .map(|(_, v)| v.clone())
        };
        let j = match cached {
            Some(v) => v,
            None => {
                let loaded = read_regular_file_limited(&path, MAX_USAGE_FILE_BYTES, 75)
                    .and_then(|text| parse_json_bounded_depth(&text, 4000, 12))
                    .filter(|v| v.is_object());
                match loaded {
                    Some(parsed) => {
                        let mut cache = USAGE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                        if cache.files.len() >= 128 {
                            cache.files.clear();
                        }
                        cache.files.insert(path, (sig, parsed.clone()));
                        parsed
                    }
                    None => {
                        // Preserve prior cached usage payload (old sig) on transient read failure.
                        let prev = {
                            let cache = USAGE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                            cache.files.get(&path).map(|(_, v)| v.clone())
                        };
                        let Some(v) = prev else {
                            continue;
                        };
                        v
                    }
                }
            }
        };
        let stem = f.strip_suffix(".json").unwrap_or(&f);
        let key = ui_string(stem, 32);
        if !key.is_empty() {
            out.insert(key, normalize_usage(&j, &day_keys, ctx.now, table));
        }
    }

    // Fallback for Grok if absent or empty unready placeholder
    let need_grok = out.get("grok").is_none_or(is_empty_placeholder);
    if need_grok
        && let Some(grok) = grok_usage_fallback(&grok_base_dir(ctx), history, &day_keys, ctx.now, table)
    {
        out.insert("grok".into(), grok);
    }

    // Fallback for OpenCode if absent or empty unready placeholder (preserves Nathan's
    // live USAGE tab even though omarchy/agents/usage/opencode.json is ready=false).
    let need_opencode = out.get("opencode").is_none_or(is_empty_placeholder);
    if need_opencode {
        let db_path = opencode_db_path(ctx);
        if let Some(sig) = sqlite_sig(&db_path) {
            let cached_rows = {
                let cache = USAGE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                cache
                    .opencode_rows
                    .get(&db_path)
                    .filter(|(s, _)| *s == sig)
                    .map(|(_, rows)| rows.clone())
            };
            let rows = match cached_rows {
                Some(r) => Some(r),
                None => match read_usage_rows(&db_path) {
                    Some(loaded) => {
                        let mut cache = USAGE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                        if cache.opencode_rows.len() >= 16 {
                            cache.opencode_rows.clear();
                        }
                        cache.opencode_rows.insert(db_path, (sig, loaded.clone()));
                        Some(loaded)
                    }
                    None => {
                        // Do NOT cache failed/locked SQLite reads; replay prior cached
                        // rows (keeping old sig) so the next tick retries.
                        let cache = USAGE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                        cache.opencode_rows.get(&db_path).map(|(_, r)| r.clone())
                    }
                },
            };
            if let Some(rows) = rows
                && let Some(raw_oc) = opencode_usage_from_rows(&rows, ctx.now)
            {
                out.insert("opencode".into(), normalize_usage(&raw_oc, &day_keys, ctx.now, table));
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    // I1–I7: opencodeUsageFromRows
    #[test]
    fn opencode_usage_rows_burn_reasoning_today_vs_lifetime() {
        let now = Utc.with_ymd_and_hms(2026, 9, 15, 14, 0, 0).unwrap().timestamp_millis();
        let rows = vec![
            OpencodeUsageRow {
                provider: "anthropic".into(),
                model: "claude-opus-5".into(),
                ts: now - 60_000,
                session: "s1".into(),
                input: 100,
                output: 10,
                reasoning: 0,
                cache_read: 9999, // excluded from burn
                cache_write: 20,
            },
            OpencodeUsageRow {
                provider: "openai".into(),
                model: "claude-opus-5".into(), // same model, different provider -> separate key
                ts: now - 3 * 86_400_000,
                session: "s2".into(),
                input: 100,
                output: 10,
                reasoning: 40, // counts as output
                cache_read: 500,
                cache_write: 20,
            },
            // Invalid rows skipped (I6)
            OpencodeUsageRow { provider: "openai".into(), model: "".into(), ts: now, ..Default::default() },
            OpencodeUsageRow { provider: "openai".into(), model: "m".into(), ts: 0, ..Default::default() },
        ];

        let raw = opencode_usage_from_rows(&rows, now).unwrap();
        assert_eq!(raw["todayPrompts"], 1);
        assert_eq!(raw["totalPrompts"], 2);
        assert_eq!(raw["todaySessions"], 1);
        assert_eq!(raw["totalSessions"], 2);
        // Burn = 100 + 10 + 0 + 20 = 130 (cache_read excluded)
        assert_eq!(raw["todayTotalTokens"], 130);
        assert_eq!(raw["todayTokensByModel"]["anthropic/claude-opus-5"], 130);
        // Reasoning added to outputTokens (10 + 40 = 50)
        assert_eq!(raw["modelUsage"]["openai/claude-opus-5"]["outputTokens"], 50);
        assert_eq!(raw["modelUsage"]["anthropic/claude-opus-5"]["cacheReadInputTokens"], 9999);

        // I7: alignDailyTokens on opencode recentDays
        let today_key = heatmap::local_day_key(now);
        assert_eq!(align_daily_tokens(raw.get("recentDays"), &[today_key]), vec![130]);

        // I5: empty or invalid -> None
        assert!(opencode_usage_from_rows(&[], now).is_none());
        assert!(
            opencode_usage_from_rows(
                &[OpencodeUsageRow { provider: "a".into(), model: "".into(), ts: now, ..Default::default() }],
                now
            )
            .is_none()
        );
    }

    // I11: alignDailyTokens maps dates, fills gaps with 0, ignores junk
    #[test]
    fn align_daily_tokens_maps_and_ignores_junk() {
        let keys: Vec<String> = (1..=7).map(|d| format!("2026-09-0{d}")).collect();
        let recent = serde_json::json!([
            {"date": "2026-09-05", "messageCount": 12},
            {"date": "2026-09-07", "messageCount": 80146806},
            {"date": "bad-date", "messageCount": 999},
            null,
            {"date": "2026-09-01", "messageCount": -5}
        ]);
        assert_eq!(
            align_daily_tokens(Some(&recent), &keys),
            vec![0, 0, 0, 0, 12, 0, 80146806]
        );

        // P2: explicit null messageCount falls back to tokens / totalTokens
        let with_nulls = serde_json::json!([
            {"date": "2026-09-02", "messageCount": null, "tokens": 500},
            {"date": "2026-09-03", "messageCount": null, "tokens": null, "totalTokens": 750}
        ]);
        assert_eq!(
            align_daily_tokens(Some(&with_nulls), &keys),
            vec![0, 500, 750, 0, 0, 0, 0]
        );
        let norm = normalize_usage(
            &serde_json::json!({"name": "OpenCode", "recentDays": with_nulls}),
            &keys,
            1_788_500_000_000,
            pricing::load_pricing(),
        );
        assert_eq!(norm.recent_days[0].message_count, 500);
        assert_eq!(norm.recent_days[1].message_count, 750);
    }

    // I13, I14, I15 + forecast math (ai-ops 22–27)
    #[test]
    fn normalize_usage_and_forecast_math() {
        let stamp = Utc.with_ymd_and_hms(2026, 8, 30, 12, 0, 0).unwrap().timestamp_millis();
        // forecast_percent
        assert!((forecast_percent(0.25, 2.0 * 3_600_000.0, 4.0 * 3_600_000.0).unwrap() - 0.5).abs() < 1e-9);
        // Immature (<3% elapsed) -> None
        assert!(forecast_percent(0.1, 3.95 * 3_600_000.0, 4.0 * 3_600_000.0).is_none());
        assert!(forecast_percent(f64::NAN, 1.0, 2.0).is_none());

        // usage_window_ms
        assert_eq!(usage_window_ms("WEEKLY"), SEVEN_DAYS_MS);
        assert_eq!(usage_window_ms("7-day"), SEVEN_DAYS_MS);
        assert_eq!(usage_window_ms("5-HOUR"), FIVE_HOURS_MS);
        assert_eq!(usage_window_ms("SESSION"), FIVE_HOURS_MS);
        assert_eq!(usage_window_ms("mystery"), 0.0);

        // limit_forecast: SESSION 25% used with 2h remaining -> 3h elapsed of 5h -> 0.25 * 5 / 3 = 0.4166...
        let reset_2h = chrono::DateTime::from_timestamp_millis(stamp + 2 * 3_600_000)
            .unwrap()
            .to_rfc3339();
        let f = limit_forecast("SESSION", "", 0.25, &reset_2h, stamp).unwrap();
        assert!((f - 0.4166666).abs() < 1e-3, "got {f}");
        let reset_young = chrono::DateTime::from_timestamp_millis(stamp + 4 * 3_600_000 + 59 * 60_000)
            .unwrap()
            .to_rfc3339();
        assert!(limit_forecast("SESSION", "", 0.25, &reset_young, stamp).is_none());

        // normalize_usage (I13, I14)
        let reset_week = chrono::DateTime::from_timestamp_millis(stamp + 3 * 86_400_000)
            .unwrap()
            .to_rfc3339();
        let mut big_models = Map::new();
        for i in 0..40 {
            big_models.insert(format!("m{i}"), serde_json::json!({"inputTokens": 100}));
        }
        let raw = serde_json::json!({
            "name": "Claude",
            "todayPrompts": "12",
            "limits": [null, "junk", {"label": "WEEKLY", "percent": "0.5", "resetsAt": reset_week}],
            "modelUsage": big_models,
            "recentDays": (0..40).map(|i| serde_json::json!({"date": format!("2026-08-{:02}", (i % 28) + 1), "messageCount": 10})).collect::<Vec<_>>(),
        });
        let day_keys: Vec<String> = heatmap::day_starts(stamp, 7)
            .into_iter()
            .map(heatmap::local_day_key)
            .collect();
        let u = normalize_usage(&raw, &day_keys, stamp, pricing::load_pricing());
        assert_eq!(u.today_prompts, 12);
        assert_eq!(u.limits.len(), 1);
        assert!((u.limits[0].percent - 0.5).abs() < 1e-9);
        assert!(u.limits[0].forecast.unwrap() > 0.5);
        assert_eq!(u.model_usage.len(), 32);
        assert_eq!(u.recent_days.len(), 31);
        assert!(u.has_token_data);
        assert!(normalize_usage_limit(&Value::Null, stamp).is_none());

        // Grok prompts-only has has_token_data == false (I14, I15)
        let grok = normalize_usage(
            &serde_json::json!({"name": "Grok", "todayPrompts": 5, "limits": [], "usageStatusText": "credits"}),
            &day_keys,
            stamp,
            pricing::load_pricing(),
        );
        assert!(!grok.has_token_data);
        assert!(grok.limits.is_empty());
        assert_eq!(grok.usage_status_text, "credits");
        assert!(grok.value.lifetime.is_none());
        assert!(grok.value.today.is_none());
    }

    // I16: grokSessionUsage
    #[test]
    fn grok_session_usage_scans_summary_files_and_skips_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 9, 15, 14, 0, 0).unwrap().timestamp_millis();
        let today_start = heatmap::local_day_start(now);
        let sroot = dir.path().join("sessions");
        let grp = sroot.join("proj1");
        std::fs::create_dir_all(&grp).unwrap();
        std::fs::write(sroot.join("session_search.sqlite"), "not a dir").unwrap();

        let today_iso = chrono::DateTime::from_timestamp_millis(now - 60_000)
            .unwrap()
            .to_rfc3339();
        let old_iso = chrono::DateTime::from_timestamp_millis(today_start - 86_400_000)
            .unwrap()
            .to_rfc3339();

        for (sid, ts, model) in [
            ("11111111-1111-1111-1111-111111111111", &today_iso, "grok-4-fast"),
            ("22222222-2222-2222-2222-222222222222", &today_iso, "grok-4.6"),
            ("33333333-3333-3333-3333-333333333333", &old_iso, "grok-4.6"),
        ] {
            let sd = grp.join(sid);
            std::fs::create_dir_all(&sd).unwrap();
            std::fs::write(
                sd.join("summary.json"),
                serde_json::json!({"info": {"id": sid}, "last_active_at": ts, "current_model_id": model}).to_string(),
            )
            .unwrap();
        }

        let res = grok_session_usage(dir.path(), today_start);
        assert_eq!(res.sessions, 3);
        assert_eq!(res.today_sessions, 2);
        assert_eq!(res.models.len(), 2);
        assert!(res.models.contains(&"grok-4-fast".to_owned()));
        assert!(res.models.contains(&"grok-4.6".to_owned()));
    }

    // I17–I21: usageModelBreakdown
    #[test]
    fn usage_model_breakdown_shares_and_edge_cases() {
        // I17: sorted by today share
        let m = usage_model_breakdown(&serde_json::json!({
            "todayTokensByModel": {"some-model-9": 300, "gpt-7-unreleased": 700}
        }));
        assert_eq!(m[0].id, "gpt-7-unreleased");
        assert!((m[0].share - 0.7).abs() < 1e-9);
        assert_eq!(m[1].id, "some-model-9");
        assert!((m[1].share - 0.3).abs() < 1e-9);

        // I18: fallback to lifetime share when no today work
        let m2 = usage_model_breakdown(&serde_json::json!({
            "modelUsage": {
                "a": {"inputTokens": 750},
                "b": {"inputTokens": 250}
            }
        }));
        assert!((m2[0].share - 0.75).abs() < 1e-9);
        assert!((m2[1].share - 0.25).abs() < 1e-9);

        // I19: lifetimeTokens = sum of all 4 fields; negatives clamped to 0
        let m3 = usage_model_breakdown(&serde_json::json!({
            "modelUsage": {
                "sum": {"inputTokens": 1, "outputTokens": 2, "cacheReadInputTokens": 4, "cacheCreationInputTokens": 8},
                "neg": {"inputTokens": -5, "outputTokens": 10}
            }
        }));
        assert_eq!(m3.iter().find(|x| x.id == "sum").unwrap().lifetime_tokens, 15);
        assert_eq!(m3.iter().find(|x| x.id == "neg").unwrap().lifetime_tokens, 10);

        // I20: sessions-only
        let m4 = usage_model_breakdown(&serde_json::json!({
            "modelSessions": {"grok-4.6": 18, "grok-4-fast": 2}
        }));
        assert_eq!(m4[0].id, "grok-4.6");
        assert_eq!(m4[0].sessions, 18);
        assert_eq!(m4[0].today_tokens, 0);
        assert_eq!(m4[0].share, 0.0);

        // I21: bad input & 200-model cap at 8
        assert!(usage_model_breakdown(&serde_json::json!({})).is_empty());
        assert!(usage_model_breakdown(&serde_json::json!({"modelUsage": "bad", "todayTokensByModel": []})).is_empty());
        let mut many = Map::new();
        for i in 0..200 {
            many.insert(format!("m-{i:03}"), serde_json::json!(i + 1));
        }
        assert_eq!(usage_model_breakdown(&serde_json::json!({"todayTokensByModel": many})).len(), 8);
    }

    #[tokio::test]
    async fn collect_usage_reads_beyond_16_files_and_runs_opencode_and_grok_fallbacks() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 9, 15, 14, 0, 0).unwrap().timestamp_millis();
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let udir = dir.path().join(".local/state/omarchy/agents/usage");
        std::fs::create_dir_all(&udir).unwrap();

        // Write 18 placeholder files alphabetically before opencode/zai
        for i in 0..18 {
            std::fs::write(
                udir.join(format!("a{i:02}.json")),
                serde_json::json!({"name": format!("A{i:02}"), "ready": false, "limits": []}).to_string(),
            )
            .unwrap();
        }
        // Real Claude usage
        std::fs::write(
            udir.join("claude.json"),
            serde_json::json!({
                "name": "Claude Code",
                "ready": true,
                "tierLabel": "Max 20x",
                "todayTotalTokens": 100_000,
                "modelUsage": {"claude-opus-5": {"inputTokens": 1_000_000, "outputTokens": 100_000}},
                "limits": [{"label": "WEEKLY", "percent": 0.4, "resetsAt": "2026-09-18T14:00:00Z"}]
            })
            .to_string(),
        )
        .unwrap();
        // Empty placeholder opencode.json with 7 all-zero recentDays (exact shape on Nathan's
        // live machine) -> SQLite fallback must activate
        std::fs::write(
            udir.join("opencode.json"),
            serde_json::json!({
                "name": "OpenCode",
                "ready": false,
                "limits": [],
                "recentDays": [
                    {"date": "2026-09-09", "messageCount": 0},
                    {"date": "2026-09-10", "messageCount": 0},
                    {"date": "2026-09-11", "messageCount": 0},
                    {"date": "2026-09-12", "messageCount": 0},
                    {"date": "2026-09-13", "messageCount": 0},
                    {"date": "2026-09-14", "messageCount": 0},
                    {"date": "2026-09-15", "messageCount": 0}
                ]
            })
            .to_string(),
        )
        .unwrap();
        // Active provider past index 16 (zai.json)
        std::fs::write(
            udir.join("zai.json"),
            serde_json::json!({"name": "Z.ai", "ready": true, "todayPrompts": 7, "limits": []}).to_string(),
        )
        .unwrap();

        // Populate opencode.db with one assistant message
        let oc_dir = dir.path().join(".local/share/opencode");
        std::fs::create_dir_all(&oc_dir).unwrap();
        let db = rusqlite::Connection::open(oc_dir.join("opencode.db")).unwrap();
        db.execute_batch("CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);")
            .unwrap();
        db.execute(
            "INSERT INTO message VALUES ('a1', 'ses_abc12345', ?1, ?2)",
            rusqlite::params![
                now - 60_000,
                serde_json::json!({
                    "role": "assistant",
                    "providerID": "kimi",
                    "modelID": "k2",
                    "tokens": {"input": 500, "output": 200, "reasoning": 100, "cache": {"read": 1000, "write": 50}}
                })
                .to_string()
            ],
        )
        .unwrap();
        drop(db);

        // Populate .grok dir for Grok fallback
        let gdir = dir.path().join(".grok/sessions/proj/11111111-2222-3333-4444-555555555555");
        std::fs::create_dir_all(&gdir).unwrap();
        std::fs::write(
            gdir.join("summary.json"),
            serde_json::json!({"last_active_at": "2026-09-15T13:00:00Z", "current_model_id": "grok-4.6"}).to_string(),
        )
        .unwrap();

        let hist = history::HistoryOutput::default();
        let usage = collect_usage(&ctx, &hist).await;
        assert!(usage.contains_key("claude"));
        assert!(usage["claude"].value.lifetime.is_some());
        assert!(usage.contains_key("zai"), "providers past alphabetical index 16 must load");
        assert_eq!(usage["zai"].today_prompts, 7);
        assert!(usage.contains_key("grok"));
        assert_eq!(usage["grok"].total_sessions, 1);
        assert!(usage.contains_key("opencode"));
        assert!(usage["opencode"].ready);
        assert_eq!(usage["opencode"].today_total_tokens, 850);
    }

    // Round 2 P1: locked opencode.db during collect_usage must not cache empty rows.
    #[tokio::test]
    async fn collect_usage_locked_opencode_db_recovers_on_next_tick() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 9, 15, 14, 0, 0).unwrap().timestamp_millis();
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let oc_dir = dir.path().join(".local/share/opencode");
        std::fs::create_dir_all(&oc_dir).unwrap();
        let db_path = oc_dir.join("opencode.db");
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO message VALUES ('a1', 'ses_abc12345', ?1, ?2)",
            rusqlite::params![
                now - 60_000,
                serde_json::json!({
                    "role": "assistant",
                    "providerID": "kimi",
                    "modelID": "k2",
                    "tokens": {"input": 500, "output": 200}
                })
                .to_string()
            ],
        )
        .unwrap();

        db.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        let hist = history::HistoryOutput::default();
        let locked = collect_usage(&ctx, &hist).await;
        assert!(
            !locked.contains_key("opencode"),
            "locked opencode.db must not populate or cache empty usage"
        );

        db.execute_batch("ROLLBACK;").unwrap();
        drop(db);
        let recovered = collect_usage(&ctx, &hist).await;
        assert!(recovered.contains_key("opencode"));
        assert_eq!(recovered["opencode"].today_total_tokens, 700);
    }
}
