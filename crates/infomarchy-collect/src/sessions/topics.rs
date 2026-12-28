//! Topic synopsis (`attachSessionTopics`, `localSessionSummary`,
//! `refineSessionTopics` via an ALREADY-LOADED Ollama model when allowed;
//! never auto-loads a model; cached in `TopicCache` / `prev.topicSummaries`).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Duration;

use indexmap::IndexMap;
use infomarchy_core::redact::{redact_credentials, truncate_chars, ui_string};
use infomarchy_core::{AiSession, LocalAiState, RecentTask};
use regex::Regex;

use crate::sessions::procfs::parse_json_bounded;
use crate::sessions::providers::clean_session_id;

pub const TOPIC_TIMEOUT_MS: u64 = 6000;
pub const TOPIC_RETRY_MS: i64 = 60_000;
pub const TOPIC_CACHE_VERSION: i64 = 2;
pub const MAX_TOPIC_REQUESTS: usize = 6;
const MAX_TOPIC_HTTP_BYTES: usize = 64 * 1024;

static TOPIC_STOP_WORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    [
        "about", "add", "after", "again", "also", "and", "are", "audit", "basically", "been",
        "being", "build", "can", "cards", "check", "could", "create", "does", "doesnt", "doing",
        "dont", "fix", "for", "from", "had", "hard", "has", "have", "implement", "in", "into",
        "is", "it", "its", "just", "last", "little", "make", "more", "need", "needed", "not",
        "of", "on", "only", "other", "part", "past", "please", "prompt", "prompts", "real",
        "really", "remove", "review", "screen", "short", "should", "some", "still", "summary",
        "than", "that", "the", "their", "them", "there", "these", "they", "this", "those",
        "through", "to", "very", "want", "was", "were", "what", "when", "where", "which",
        "while", "with", "work", "working", "would", "your",
    ]
    .into_iter()
    .collect()
});

static ACT_SUMMARIZE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(summar\w*|synopsis|topic)\b").expect("static regex"));
static ACT_SIMPLIFY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(remove\w*|simplif\w*|declutter\w*|duplicate|dont want|don't want|only)\b")
        .expect("static regex")
});
static ACT_FIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(fix\w*|bug|broken|hard to|doesnt|doesn't|issue|crash|error|scroll\w*)\b")
        .expect("static regex")
});
static ACT_REVIEW: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(audit|review|check|verify|inspect)\b").expect("static regex"));
static ACT_RESEARCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(research\w*|compare|investigat\w*|find out)\b").expect("static regex")
});
static ACT_BUILD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(add|build\w*|creat\w*|implement\w*|introduc\w*|make)\b").expect("static regex")
});

static TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-z][a-z0-9-]{2,}").expect("static regex"));
static DASH_UNDER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[-_]+").expect("static regex"));
static WORD_AI_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bAi\b").expect("static regex"));
static LOOPBACK_V4_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$").expect("static regex"));

#[derive(Debug, Default, Clone)]
pub struct TopicCache {
    pub summaries: HashMap<String, serde_json::Value>,
}

/// Prettify a project/cwd path for topic synopses (`~/nixfred.infomarchy` → `Infomarchy`).
pub fn topic_project_label(project: &str, cwd: &str) -> String {
    let source = if !project.is_empty() { project } else { cwd };
    let raw = source.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let clean = raw
        .split('.')
        .rfind(|s| !s.is_empty())
        .unwrap_or(raw);
    if clean.is_empty() || clean == "~" {
        return String::new();
    }
    let spaced = DASH_UNDER_RE.replace_all(clean, " ");
    // Title-case word starts (ASCII word boundaries, matching JS `/\b\w/g`).
    let mut out = String::with_capacity(spaced.len());
    let mut prev_is_word = false;
    for ch in spaced.chars() {
        let is_word = ch.is_ascii_alphanumeric() || ch == '_';
        if is_word && !prev_is_word {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push(ch);
        }
        prev_is_word = is_word;
    }
    WORD_AI_RE.replace_all(&out, "AI").into_owned()
}

/// Return up to 5 newest recent prompts matching `(session.provider, id ∈ session.session_ids)`.
pub fn exact_session_entries<'a>(
    session: &AiSession,
    recent: &'a [RecentTask],
) -> Vec<&'a RecentTask> {
    let mut ids = HashSet::new();
    if session.session_ids.is_empty() {
        let id = clean_session_id(&session.session);
        if !id.is_empty() {
            ids.insert(id);
        }
    } else {
        for raw in &session.session_ids {
            let id = clean_session_id(raw);
            if !id.is_empty() {
                ids.insert(id);
            }
        }
    }
    if ids.is_empty() {
        return Vec::new();
    }
    let mut matched: Vec<&RecentTask> = recent
        .iter()
        .filter(|e| e.provider == session.provider && ids.contains(&clean_session_id(&e.session)))
        .collect();
    matched.sort_by_key(|a| std::cmp::Reverse(a.ts));
    matched.truncate(5);
    matched
}

/// Build a concise local multi-turn topic synopsis from redacted recent prompts.
pub fn local_session_summary(session: &AiSession, entries: &[&RecentTask]) -> String {
    let latest = entries
        .first()
        .map(|e| redact_credentials(&e.text).to_lowercase())
        .unwrap_or_default();

    let action = if ACT_SUMMARIZE.is_match(&latest) {
        "Summarizing"
    } else if ACT_SIMPLIFY.is_match(&latest) {
        "Simplifying"
    } else if ACT_FIX.is_match(&latest) {
        "Fixing"
    } else if ACT_REVIEW.is_match(&latest) {
        "Reviewing"
    } else if ACT_RESEARCH.is_match(&latest) {
        "Researching"
    } else if ACT_BUILD.is_match(&latest) {
        "Building"
    } else {
        "Improving"
    };

    // IndexMap preserves insertion order so tie-breaking matches JS Map + stable sort.
    let mut scores: IndexMap<String, u32> = IndexMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let weight = 5u32.saturating_sub(index as u32).max(1);
        let lower = redact_credentials(&entry.text).to_lowercase();
        for m in TOKEN_RE.find_iter(&lower) {
            let token = m.as_str();
            let word = match token {
                "session" => "sessions",
                "scrolling" | "scroll" | "scrollbar" => "scrolling",
                "card" => "cards",
                "dashboard" => "dashboard",
                other => other,
            };
            if TOPIC_STOP_WORDS.contains(word) || word.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            *scores.entry(word.to_owned()).or_insert(0) += weight;
        }
    }

    let project = topic_project_label(&session.project, &session.cwd);
    let project_lower = project.to_lowercase();
    let mut ranked: Vec<(String, u32)> = scores
        .into_iter()
        .filter(|(w, _)| *w != project_lower)
        .collect();
    ranked.sort_by_key(|a| std::cmp::Reverse(a.1));
    let keywords: Vec<String> = ranked.into_iter().take(2).map(|(w, _)| w).collect();

    let mut subject_parts = Vec::with_capacity(3);
    if !project.is_empty() {
        subject_parts.push(project);
    }
    subject_parts.extend(keywords);
    let subject = if subject_parts.is_empty() {
        "active session".to_owned()
    } else {
        subject_parts.join(" ")
    };

    let combined = format!("{action} {subject}");
    let words: Vec<&str> = combined.split_whitespace().take(7).collect();
    let joined = words.join(" ");
    truncate_chars(&ui_string(&joined, 64), 64).trim().to_owned()
}

/// Clean and bound an Ollama-generated summary (max 8 words, 72 chars, redacted).
pub fn clean_generated_summary(value: &str) -> String {
    let no_nl = value.replace(['\r', '\n'], " ");
    let no_md: String = no_nl
        .chars()
        .filter(|&c| !matches!(c, '*' | '_' | '#'))
        .collect();
    let trimmed = no_md
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '-'))
        .trim_end_matches(|c: char| {
            c.is_whitespace()
                || matches!(c, '"' | '\'' | '`' | '*' | '.' | '!' | ',' | ':' | ';' | '-')
        });
    let words: Vec<&str> = trimmed.split_whitespace().take(8).collect();
    let joined = redact_credentials(&words.join(" "));
    truncate_chars(&ui_string(&joined, 72), 72).trim().to_owned()
}

/// Attach local topic synopses and `topic_at` to all live sessions.
/// Preserves Grok Bot roster-expanded topics when no recent prompts exist.
pub fn attach_session_topics(sessions: &mut [AiSession], recent: &[RecentTask]) {
    for session in sessions.iter_mut() {
        if session.provider == "grok-bot"
            && session.name == "Grok Bot"
            && !session.topic.is_empty()
        {
            continue;
        }
        let entries = exact_session_entries(session, recent);
        session.topic = local_session_summary(session, &entries);
        session.topic_at = entries.first().map(|e| e.ts).unwrap_or(0);
    }
}

/// Return cached summary iff `v == 2`, fingerprint and model match, and summary is non-empty.
pub fn topic_cache_hit(cached: Option<&serde_json::Value>, fingerprint: &str, model: &str) -> String {
    let Some(obj) = cached.and_then(|v| v.as_object()) else {
        return String::new();
    };
    if obj.get("v").and_then(|v| v.as_i64()) != Some(TOPIC_CACHE_VERSION) {
        return String::new();
    }
    if obj.get("fingerprint").and_then(|v| v.as_str()) != Some(fingerprint) {
        return String::new();
    }
    if obj.get("model").and_then(|v| v.as_str()) != Some(model) {
        return String::new();
    }
    obj.get("summary")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_default()
}

/// True when a versioned failure entry for `(fingerprint, model)` is still within the 60 s backoff.
pub fn topic_retry_blocked(
    cached: Option<&serde_json::Value>,
    fingerprint: &str,
    model: &str,
    stamp: i64,
) -> bool {
    let Some(obj) = cached.and_then(|v| v.as_object()) else {
        return false;
    };
    if obj.get("v").and_then(|v| v.as_i64()) != Some(TOPIC_CACHE_VERSION) {
        return false;
    }
    if obj.get("fingerprint").and_then(|v| v.as_str()) != Some(fingerprint) {
        return false;
    }
    if obj.get("model").and_then(|v| v.as_str()) != Some(model) {
        return false;
    }
    let failed_at = obj.get("failedAt").and_then(|v| v.as_i64()).unwrap_or(0);
    failed_at > 0 && stamp - failed_at < TOPIC_RETRY_MS
}

/// Keep all `live_keys` plus the most-recently checked inactive entries, capped at `limit`.
pub fn prune_topic_cache(
    cache: &HashMap<String, serde_json::Value>,
    live_keys: &HashSet<String>,
    limit: usize,
) -> HashMap<String, serde_json::Value> {
    let mut kept: Vec<(String, serde_json::Value)> = cache
        .iter()
        .filter(|(k, _)| live_keys.contains(k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut rest: Vec<(String, serde_json::Value)> = cache
        .iter()
        .filter(|(k, _)| !live_keys.contains(k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    rest.sort_by(|a, b| {
        let ca = a.1.get("checkedAt").and_then(|v| v.as_i64()).unwrap_or(0);
        let cb = b.1.get("checkedAt").and_then(|v| v.as_i64()).unwrap_or(0);
        cb.cmp(&ca)
    });
    kept.extend(rest);
    kept.into_iter().take(limit).collect()
}

/// True only when `host_value` points to a loopback Ollama host (`localhost`, `::1`, `127.x.x.x`).
pub fn ollama_host_is_local(host_value: Option<&str>) -> bool {
    let raw = host_value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("http://127.0.0.1:11434");
    let candidate = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    };
    let Ok(url) = reqwest::Url::parse(&candidate) else {
        return false;
    };
    let Some(host_raw) = url.host_str() else {
        return false;
    };
    let host = host_raw
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    host == "localhost" || host == "::1" || LOOPBACK_V4_RE.is_match(&host)
}

/// Check whether automatic Ollama topic refinement is permitted under env policy.
/// `INFOMARCHY_SKIP_REFINEMENT == "1"` always wins over loopback and remote opt-in.
pub fn topic_refinement_allowed(
    skip_refinement: Option<&str>,
    allow_remote: Option<&str>,
    ollama_host: Option<&str>,
) -> bool {
    if skip_refinement == Some("1") {
        return false;
    }
    allow_remote == Some("1") || ollama_host_is_local(ollama_host)
}

fn content_fingerprint(entries: &[&RecentTask]) -> String {
    // Stable FNV-1a 64-bit hash over JSON array of [ts, text].
    let payload = serde_json::to_string(
        &entries
            .iter()
            .map(|e| (e.ts, e.text.as_str()))
            .collect::<Vec<_>>(),
    )
    .unwrap_or_default();
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in payload.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash.to_string()
}

/// Refine topics with an ALREADY-LOADED local Ollama model when enabled and permitted.
/// Never loads or pulls a model; caches hits and 60 s failure backoffs in `cache`.
pub async fn refine_session_topics(
    sessions: &mut [AiSession],
    recent: &[RecentTask],
    ollama: &LocalAiState,
    cache: &mut TopicCache,
    enabled: bool,
) {
    let previous = cache.summaries.clone();
    let mut next: HashMap<String, serde_json::Value> = previous
        .iter()
        .filter(|(_, v)| v.get("v").and_then(|x| x.as_i64()) == Some(TOPIC_CACHE_VERSION))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    let skip_env = std::env::var("INFOMARCHY_SKIP_REFINEMENT").ok();
    let allow_remote = std::env::var("INFOMARCHY_ALLOW_REMOTE_OLLAMA").ok();
    let env_host = std::env::var("OLLAMA_HOST").ok();
    let effective_host = ollama
        .host
        .as_deref()
        .filter(|s| !s.is_empty())
        .or(env_host.as_deref());

    let allowed = enabled
        && topic_refinement_allowed(
            skip_env.as_deref(),
            allow_remote.as_deref(),
            effective_host,
        );

    // STRICT INVARIANT: ONLY use an already-loaded model (`ollama.loaded[0]`). Never auto-load!
    let model = if allowed {
        ollama
            .loaded
            .first()
            .map(|m| m.name.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("")
    } else {
        ""
    };

    let host_raw = effective_host.unwrap_or("http://127.0.0.1:11434");
    let base = if host_raw.starts_with("http://") || host_raw.starts_with("https://") {
        host_raw.trim_end_matches('/').to_owned()
    } else {
        format!("http://{}", host_raw.trim_end_matches('/'))
    };

    let now = infomarchy_core::now_ms();
    let mut live_keys = HashSet::new();
    let mut pending: Vec<(usize, String, String, String)> = Vec::new();

    for (idx, session) in sessions.iter_mut().enumerate() {
        let entries = exact_session_entries(session, recent);
        if entries.is_empty() {
            continue;
        }
        let first_id = session
            .session_ids
            .iter()
            .map(|id| clean_session_id(id))
            .find(|id| !id.is_empty())
            .unwrap_or_else(|| session.pid.to_string());
        let key = format!("{}:{first_id}", session.provider);
        live_keys.insert(key.clone());

        if model.is_empty() {
            continue;
        }
        let fp = content_fingerprint(&entries);
        let cached = previous.get(&key);
        let hit = topic_cache_hit(cached, &fp, model);
        if !hit.is_empty() {
            session.topic = hit;
            continue;
        }
        if topic_retry_blocked(cached, &fp, model, now) {
            continue;
        }
        if pending.len() >= MAX_TOPIC_REQUESTS {
            continue;
        }

        let label = topic_project_label(&session.project, &session.cwd);
        let req_lines: Vec<String> = entries
            .iter()
            .map(|e| {
                let clean = truncate_chars(&redact_credentials(&e.text), 320);
                format!("- {clean}")
            })
            .collect();
        let prompt = format!(
            "Summarize the current work as a specific 3-7 word gerund phrase. Do not quote a request. No punctuation or preamble.\nProject: {label}\nRecent requests:\n{}",
            req_lines.join("\n")
        );
        pending.push((idx, key, fp, prompt));
    }

    if !pending.is_empty()
        && let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_millis(TOPIC_TIMEOUT_MS))
            .build()
    {
        let endpoint = format!("{base}/api/generate");
        let futs = pending.into_iter().map(|(idx, key, fp, prompt)| {
            let client = client.clone();
            let endpoint = endpoint.clone();
            let model_owned = model.to_owned();
            async move {
                let body = serde_json::json!({
                    "model": model_owned,
                    "prompt": prompt,
                    "stream": false,
                    "options": { "temperature": 0.1, "num_predict": 20 }
                });
                let generated = match client.post(&endpoint).json(&body).send().await {
                    Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                        Ok(bytes) if bytes.len() <= MAX_TOPIC_HTTP_BYTES => {
                            let text = String::from_utf8_lossy(&bytes);
                            parse_json_bounded(&text, 256, 6)
                                .and_then(|v| {
                                    v.get("response")
                                        .and_then(|r| r.as_str())
                                        .map(clean_generated_summary)
                                })
                                .unwrap_or_default()
                        }
                        _ => String::new(),
                    },
                    _ => String::new(),
                };
                (idx, key, fp, generated)
            }
        });

        let results = futures::future::join_all(futs).await;
        for (idx, key, fp, generated) in results {
            if !generated.is_empty() {
                sessions[idx].topic = generated.clone();
                next.insert(
                    key,
                    serde_json::json!({
                        "v": TOPIC_CACHE_VERSION,
                        "fingerprint": fp,
                        "model": model,
                        "summary": generated,
                        "checkedAt": now,
                    }),
                );
            } else {
                next.insert(
                    key,
                    serde_json::json!({
                        "v": TOPIC_CACHE_VERSION,
                        "fingerprint": fp,
                        "model": model,
                        "failedAt": now,
                        "checkedAt": now,
                    }),
                );
            }
        }
    }

    cache.summaries = prune_topic_cache(&next, &live_keys, 64);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sess(provider: &str, project: &str, ids: &[&str]) -> AiSession {
        AiSession {
            provider: provider.into(),
            project: project.into(),
            session_ids: ids.iter().map(|s| (*s).to_owned()).collect(),
            ..Default::default()
        }
    }

    fn task(provider: &str, session: &str, ts: i64, text: &str) -> RecentTask {
        RecentTask {
            provider: provider.into(),
            session: session.into(),
            ts,
            text: text.into(),
            ..Default::default()
        }
    }

    #[test]
    fn attach_session_topics_e1_e2() {
        let mut sessions = vec![
            sess("codex", "~/nixfred.infomarchy", &["session-a"]),
            sess("claude", "~/auth-service", &["session-a"]),
            sess("codex", "~/local-ai", &["session-b"]),
        ];
        let recent = vec![
            task("codex", "session-a", 100, "fix scrollbar behavior"),
            task("claude", "session-a", 250, "review authentication failures"),
            task("codex", "session-b", 200, "add ollama model controls"),
            task("codex", "session-a", 300, "the scrolling in past prompts is hard to scroll"),
        ];
        attach_session_topics(&mut sessions, &recent);
        let got: Vec<(&str, i64)> = sessions.iter().map(|s| (s.topic.as_str(), s.topic_at)).collect();
        assert_eq!(
            got,
            vec![
                ("Fixing Infomarchy scrolling behavior", 300),
                ("Reviewing Auth Service authentication failures", 250),
                ("Building Local AI ollama model", 200),
            ]
        );
        assert!(!sessions[0].topic.contains(&recent[3].text));

        // E2: no matching history
        let mut s2 = vec![sess("codex", "~/Infomarchy", &[])];
        attach_session_topics(&mut s2, &[task("codex", "another", 100, "wrong session")]);
        assert_eq!(s2[0].topic, "Improving Infomarchy");
        assert_eq!(s2[0].topic_at, 0);
    }

    #[test]
    fn clean_and_local_summary_e3_e4() {
        assert_eq!(
            clean_generated_summary(
                "\n**Improving live session summaries.**\nextra ignored words beyond the allowed maximum here"
            ),
            "Improving live session summaries. extra ignored words beyond"
        );
        let s = sess("codex", "~/Infomarchy", &[]);
        let t = task("codex", "s", 1, "make a real short summary of live sessions");
        assert_eq!(local_session_summary(&s, &[&t]), "Summarizing Infomarchy live sessions");
    }

    #[test]
    fn topic_cache_hit_retry_and_prune_e5_e6_e7() {
        let hit = serde_json::json!({"v": 2, "fingerprint": "f", "model": "m", "summary": "Fixing the thing"});
        let failed = serde_json::json!({"v": 2, "fingerprint": "f", "model": "m", "failedAt": 1000});
        let other = serde_json::json!({"v": 2, "fingerprint": "f", "model": "other", "summary": "s"});
        let legacy = serde_json::json!({"fingerprint": "f", "model": "m", "summary": "Improving Pi", "checkedAt": 1});

        assert_eq!(topic_cache_hit(Some(&hit), "f", "m"), "Fixing the thing");
        assert_eq!(topic_cache_hit(Some(&failed), "f", "m"), "");
        assert_eq!(topic_cache_hit(Some(&other), "f", "m"), "");
        assert_eq!(topic_cache_hit(Some(&legacy), "f", "m"), "");

        assert!(!topic_retry_blocked(Some(&legacy), "f", "m", 2));
        assert!(topic_retry_blocked(Some(&failed), "f", "m", 1000 + 30_000));
        assert!(!topic_retry_blocked(Some(&failed), "f", "m", 1000 + 61_000));
        assert!(!topic_retry_blocked(Some(&failed), "different", "m", 1000 + 1));

        let mut cache = HashMap::new();
        for i in 0..300 {
            cache.insert(format!("claude:dead-{i}"), serde_json::json!({"summary": "s", "checkedAt": i}));
        }
        cache.insert("claude:alive".into(), serde_json::json!({"summary": "live", "checkedAt": 0}));
        let live: HashSet<String> = ["claude:alive".to_owned()].into_iter().collect();
        let pruned = prune_topic_cache(&cache, &live, 64);
        assert_eq!(pruned.len(), 64);
        assert!(pruned.contains_key("claude:alive"));
    }

    #[test]
    fn ollama_host_and_refinement_policy_e8_e9() {
        assert!(ollama_host_is_local(None));
        assert!(ollama_host_is_local(Some("http://127.0.0.1:11434")));
        assert!(ollama_host_is_local(Some("localhost:11434")));
        assert!(ollama_host_is_local(Some("http://[::1]:11434")));
        assert!(!ollama_host_is_local(Some("http://100.68.193.41:11434")));
        assert!(!ollama_host_is_local(Some("http://0.0.0.0:11434")));
        assert!(!ollama_host_is_local(Some("https://shared.example")));
        assert!(!ollama_host_is_local(Some("not a url at all ::")));

        assert!(!topic_refinement_allowed(None, None, Some("http://100.68.193.41:11434")));
        assert!(topic_refinement_allowed(None, Some("1"), Some("http://100.68.193.41:11434")));
        assert!(topic_refinement_allowed(None, None, Some("http://127.0.0.1:11434")));
        assert!(!topic_refinement_allowed(Some("1"), None, Some("http://127.0.0.1:11434")));
        assert!(!topic_refinement_allowed(Some("1"), None, None));
        assert!(!topic_refinement_allowed(Some("1"), Some("1"), Some("http://100.68.193.41:11434")));
        assert!(topic_refinement_allowed(Some("0"), None, Some("http://127.0.0.1:11434")));
        assert!(topic_refinement_allowed(Some("true"), None, Some("http://127.0.0.1:11434")));
    }

    #[tokio::test]
    async fn refine_never_calls_ollama_when_no_model_loaded() {
        let mut sessions = vec![sess("codex", "~/Infomarchy", &["session-a"])];
        sessions[0].topic = "Fixing Infomarchy".into();
        let recent = vec![task("codex", "session-a", 100, "fix something")];
        let ollama = LocalAiState {
            present: true,
            up: true,
            loaded: vec![], // nothing loaded — MUST NOT auto-load!
            host: Some("http://127.0.0.1:9".into()),
            ..Default::default()
        };
        let mut cache = TopicCache::default();
        refine_session_topics(&mut sessions, &recent, &ollama, &mut cache, true).await;
        assert_eq!(sessions[0].topic, "Fixing Infomarchy");
        assert!(cache.summaries.is_empty());
    }
}
