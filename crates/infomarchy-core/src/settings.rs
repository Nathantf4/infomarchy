//! `~/.local/state/infomarchy/dashboard.json` (version 4) — a faithful port of
//! `InfoSettings.qml` `applyConfig()` / `persist()`.
//!
//! Loading is lenient field-by-field exactly like the QML (a bad field falls
//! back to its default, never the whole file). Unknown keys are preserved in
//! [`DashboardSettings::extra`] and written back, so a file shared with the
//! QML plugin round-trips without loss.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SETTINGS_VERSION: u32 = 4;
pub const MAX_PINS: usize = 200;
pub const MAX_SEEN_CHANGES: usize = 64;
pub const PRIVACY_UNLOCK_NEEDED: u32 = 3;
pub const PRIVACY_UNLOCK_MS: u64 = 2000;

/// Section id → chip label, in chip-strip order (`definitions`).
pub const SECTION_DEFINITIONS: &[(&str, &str)] = &[
    ("needs", "NEXT ACTIONS"),
    ("sessions", "SESSIONS"),
    ("activity", "ACTIVITY"),
    ("github", "GITHUB"),
    ("recent", "RECENT"),
    ("usage", "USAGE"),
    ("localAi", "LOCAL AI"),
    ("machine", "MACHINE"),
    ("changes", "CHANGES"),
    ("projects", "PROJECTS"),
    ("media", "MEDIA"),
    ("gitea", "GITEA"),
    ("upstairs", "UPSTAIRS MACHINE"),
    ("procs", "PROCESSES"),
];

/// Rust-only extension sections: `(id, label, default_enabled)`. Kept out of
/// `sections`/`rightOrder` normalization so the QML plugin and the Rust build
/// can share one `dashboard.json`. `lanes` = optional HEADLESS LANES card
/// (UI_SPEC §5.13), default OFF to preserve Nathan's 1:1 layout.
pub const EXTENSION_SECTIONS: &[(&str, &str, bool)] = &[("lanes", "HEADLESS LANES", false)];

pub const RIGHT_ORDER_ALLOWED: &[&str] = &["usage", "localAi", "machine", "upstairs", "media"];
pub const OPS_ORDER_ALLOWED: &[&str] = &["changes", "needs", "projects"];

/// Snooze sentinel in `attentionMuted`: dismissed until it changes.
pub const MUTE_DISMISSED: i64 = -1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSettings {
    pub version: u32,
    /// Section id → enabled. Missing ids are enabled (`sections[id] !== false`).
    pub sections: IndexMap<String, bool>,
    /// Attention key → snooze-until epoch ms, or `-1` = dismissed.
    pub attention_muted: IndexMap<String, i64>,
    /// `provider:session:ts` → true.
    pub pinned_prompts: IndexMap<String, bool>,
    /// Repo path → last seen change fingerprint. Insertion order = recency.
    pub seen_changes: IndexMap<String, String>,
    /// Notification dedup key → time it was shown (epoch ms).
    pub notification_events: IndexMap<String, i64>,
    /// Provider → desktop notifications enabled.
    pub notification_providers: IndexMap<String, bool>,
    pub notifications_enabled: bool,
    /// Session group id → collapsed (defaults: `grok-bot: true`).
    pub session_groups: IndexMap<String, bool>,
    /// Minutes of idleness before a session counts as quiet (0..=10080).
    pub session_quiet_minutes: u32,
    pub hide_quiet_sessions: bool,
    /// Legacy (video wallpaper audio). Kept for round-trip; unused by Rust.
    pub video_audio: bool,
    pub quiet_hours_enabled: bool,
    pub quiet_start_hour: u8,
    pub quiet_end_hour: u8,
    pub selected_ollama_model: String,
    /// Normalized `http(s)://host[:port]`, `""` = default local host.
    pub ollama_host: String,
    pub dashboard_visible: bool,
    pub privacy_mode: bool,
    pub right_order: Vec<String>,
    pub ops_order: Vec<String>,
    /// Unknown keys (future layout/width settings), preserved verbatim.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl Default for DashboardSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            sections: IndexMap::new(),
            attention_muted: IndexMap::new(),
            pinned_prompts: IndexMap::new(),
            seen_changes: IndexMap::new(),
            notification_events: IndexMap::new(),
            notification_providers: IndexMap::new(),
            notifications_enabled: true,
            session_groups: IndexMap::new(),
            session_quiet_minutes: 60,
            hide_quiet_sessions: true,
            video_audio: false,
            quiet_hours_enabled: false,
            quiet_start_hour: 22,
            quiet_end_hour: 8,
            selected_ollama_model: String::new(),
            ollama_host: String::new(),
            dashboard_visible: true,
            privacy_mode: false,
            right_order: normalized_order(None, RIGHT_ORDER_ALLOWED, true),
            ops_order: normalized_order(None, OPS_ORDER_ALLOWED, false),
            extra: serde_json::Map::new(),
        }
    }
}

const KNOWN_KEYS: &[&str] = &[
    "version", "sections", "attentionMuted", "pinnedPrompts", "seenChanges", "notificationEvents",
    "notificationProviders", "notificationsEnabled", "sessionGroups", "sessionQuietMinutes",
    "hideQuietSessions", "videoAudio", "quietHoursEnabled", "quietStartHour", "quietEndHour",
    "selectedOllamaModel", "ollamaHost", "dashboardVisible", "privacyMode", "rightOrder", "opsOrder",
];

fn obj_map<T>(v: Option<&Value>, f: impl Fn(&Value) -> Option<T>) -> IndexMap<String, T> {
    match v {
        Some(Value::Object(m)) => m.iter().filter_map(|(k, v)| f(v).map(|t| (k.clone(), t))).collect(),
        _ => IndexMap::new(),
    }
}

fn js_int(v: Option<&Value>) -> Option<i64> {
    // Number.isInteger
    let n = v?.as_f64()?;
    (n.fract() == 0.0 && n.is_finite()).then_some(n as i64)
}

impl DashboardSettings {
    /// Parse with `applyConfig()` semantics. Invalid JSON → defaults.
    pub fn from_json_lenient(raw: &str) -> Self {
        let parsed: Value = match serde_json::from_str(if raw.trim().is_empty() { "{}" } else { raw }) {
            Ok(v) => v,
            Err(_) => return Self::default(),
        };
        let Some(p) = parsed.as_object() else { return Self::default() };
        let g = |k: &str| p.get(k);
        let model = g("selectedOllamaModel").and_then(Value::as_str).unwrap_or("");
        let model_ok = !model.is_empty()
            && model.len() <= 256
            && model.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && model.chars().all(|c| c.is_ascii_alphanumeric() || "._:/-".contains(c));
        let extra = p
            .iter()
            .filter(|(k, _)| !KNOWN_KEYS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Self {
            version: SETTINGS_VERSION,
            sections: obj_map(g("sections"), Value::as_bool),
            attention_muted: obj_map(g("attentionMuted"), |v| v.as_f64().map(|f| f as i64)),
            pinned_prompts: obj_map(g("pinnedPrompts"), Value::as_bool),
            seen_changes: obj_map(g("seenChanges"), |v| v.as_str().map(str::to_owned)),
            notification_events: obj_map(g("notificationEvents"), |v| v.as_f64().map(|f| f as i64)),
            notification_providers: obj_map(g("notificationProviders"), Value::as_bool),
            notifications_enabled: g("notificationsEnabled").and_then(Value::as_bool).unwrap_or(true),
            session_groups: obj_map(g("sessionGroups"), Value::as_bool),
            session_quiet_minutes: js_int(g("sessionQuietMinutes")).map(|n| n.clamp(0, 10080) as u32).unwrap_or(60),
            hide_quiet_sessions: g("hideQuietSessions") != Some(&Value::Bool(false)),
            video_audio: g("videoAudio") == Some(&Value::Bool(true)),
            quiet_hours_enabled: g("quietHoursEnabled") == Some(&Value::Bool(true)),
            quiet_start_hour: js_int(g("quietStartHour")).map(|n| n.clamp(0, 23) as u8).unwrap_or(22),
            quiet_end_hour: js_int(g("quietEndHour")).map(|n| n.clamp(0, 23) as u8).unwrap_or(8),
            selected_ollama_model: if model_ok { model.to_owned() } else { String::new() },
            ollama_host: normalize_ollama_host(g("ollamaHost").and_then(Value::as_str).unwrap_or("")),
            dashboard_visible: g("dashboardVisible").and_then(Value::as_bool).unwrap_or(true),
            privacy_mode: g("privacyMode") == Some(&Value::Bool(true)),
            right_order: normalized_order(g("rightOrder"), RIGHT_ORDER_ALLOWED, true),
            ops_order: normalized_order(g("opsOrder"), OPS_ORDER_ALLOWED, false),
            extra,
        }
    }

    /// `sectionEnabled(id)`: anything but an explicit `false` is enabled.
    /// Extension sections use their own default when absent.
    pub fn section_enabled(&self, id: &str) -> bool {
        match self.sections.get(id) {
            Some(v) => *v,
            None => EXTENSION_SECTIONS.iter().find(|(e, _, _)| *e == id).is_none_or(|(_, _, d)| *d),
        }
    }

    /// Session group collapsed? (`sessionGroupDefaults = { "grok-bot": true }`).
    pub fn session_group_collapsed(&self, id: &str) -> bool {
        self.session_groups.get(id).copied().unwrap_or(id == "grok-bot")
    }

    /// Quiet hours active at local `hour` (wraps midnight, e.g. 22→8).
    pub fn in_quiet_hours(&self, hour: u8) -> bool {
        if !self.quiet_hours_enabled {
            return false;
        }
        let (s, e) = (self.quiet_start_hour, self.quiet_end_hour);
        if s == e {
            false
        } else if s < e {
            hour >= s && hour < e
        } else {
            hour >= s || hour < e
        }
    }

    /// The pruned copy `persist()` writes (live snoozes/dismissals only, ≤200
    /// newest pins, ≤64 most-recent seen changes).
    pub fn pruned(&self, now_ms: i64) -> Self {
        let mut out = self.clone();
        out.version = SETTINGS_VERSION;
        out.attention_muted.retain(|_, until| *until < 0 || *until > now_ms);
        let pins: Vec<String> =
            self.pinned_prompts.iter().filter(|(_, v)| **v).map(|(k, _)| k.clone()).collect();
        out.pinned_prompts = if pins.len() <= MAX_PINS {
            pins.into_iter().map(|k| (k, true)).collect()
        } else {
            let ts = |k: &str| k.rsplit(':').next().and_then(|t| t.parse::<f64>().ok()).unwrap_or(f64::NAN);
            let mut sorted = pins;
            sorted.sort_by(|a, b| ts(b).partial_cmp(&ts(a)).unwrap_or(std::cmp::Ordering::Equal));
            sorted.into_iter().take(MAX_PINS).map(|k| (k, true)).collect()
        };
        let seen: Vec<(String, String)> = self
            .seen_changes
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let skip = seen.len().saturating_sub(MAX_SEEN_CHANGES);
        out.seen_changes = seen.into_iter().skip(skip).collect();
        out.right_order = normalized_order(
            Some(&Value::from(self.right_order.clone())),
            RIGHT_ORDER_ALLOWED,
            true,
        );
        out.ops_order = normalized_order(Some(&Value::from(self.ops_order.clone())), OPS_ORDER_ALLOWED, false);
        out
    }

    /// Pretty JSON + trailing newline, exactly like `persist()`.
    pub fn to_json_pretty(&self, now_ms: i64) -> String {
        let mut s = serde_json::to_string_pretty(&self.pruned(now_ms)).unwrap_or_else(|_| "{}".into());
        s.push('\n');
        s
    }
}

/// `normalizedRightOrder` / `normalizedOpsOrder`: keep allowed, dedupe, then
/// append missing ids (`upstairs` is inserted right after `machine` for the
/// right column).
pub fn normalized_order(value: Option<&Value>, allowed: &[&str], upstairs_after_machine: bool) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    if let Some(Value::Array(items)) = value {
        for it in items {
            if let Some(s) = it.as_str()
                && allowed.contains(&s)
                && !result.iter().any(|r| r == s)
            {
                result.push(s.to_owned());
            }
        }
    }
    for id in allowed {
        if result.iter().any(|r| r == id) {
            continue;
        }
        let after = if upstairs_after_machine && *id == "upstairs" {
            result.iter().position(|r| r == "machine")
        } else {
            None
        };
        match after {
            Some(i) => result.insert(i + 1, (*id).to_owned()),
            None => result.push((*id).to_owned()),
        }
    }
    result
}

/// `normalizeOllamaHost`: `http(s)://host[:port]`, no credentials/query/fragment.
pub fn normalize_ollama_host(raw: &str) -> String {
    let mut value = raw.trim().to_owned();
    if value.is_empty() {
        return String::new();
    }
    if !value.starts_with("http://") && !value.starts_with("https://") {
        value = format!("http://{value}");
    }
    if value.contains('@') || value.contains('?') || value.contains('#') {
        return String::new();
    }
    let re = regex::Regex::new(r"^(https?)://(\[[0-9a-fA-F:]+\]|localhost|[A-Za-z0-9.-]{1,253})(?::(\d{1,5}))?/?$")
        .expect("static regex");
    let Some(m) = re.captures(&value) else { return String::new() };
    let scheme = &m[1];
    let host = &m[2];
    let port: u32 = match m.get(3) {
        Some(p) => p.as_str().parse().unwrap_or(0),
        None => if scheme == "https" { 443 } else { 80 },
    };
    if !(1..=65535).contains(&port) {
        return String::new();
    }
    match m.get(3) {
        Some(_) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NATHAN_LIKE: &str = r#"{"version":4,"sections":{"usage":true,"media":false,"localAi":false,"recent":false},
      "attentionMuted":{},"pinnedPrompts":{},"seenChanges":{"~/quant":"1","~":"2"},
      "notificationEvents":{"ended:claude:x:1":1796764925693},"notificationProviders":{"hermes":true},
      "notificationsEnabled":false,"sessionGroups":{},"sessionQuietMinutes":60,"hideQuietSessions":true,
      "videoAudio":false,"quietHoursEnabled":false,"quietStartHour":22,"quietEndHour":8,
      "selectedOllamaModel":"","ollamaHost":"","dashboardVisible":true,"privacyMode":false,
      "rightOrder":["usage","localAi","machine","upstairs","media"],"opsOrder":["changes","projects","needs"]}"#;

    #[test]
    fn loads_nathan_shape_verbatim() {
        let s = DashboardSettings::from_json_lenient(NATHAN_LIKE);
        assert!(!s.notifications_enabled);
        assert!(!s.section_enabled("media"));
        assert!(s.section_enabled("procs"), "absent section defaults on");
        assert!(!s.section_enabled("lanes"), "extension sections default off");
        assert_eq!(s.ops_order, ["changes", "projects", "needs"]);
        assert_eq!(s.seen_changes.keys().collect::<Vec<_>>(), ["~/quant", "~"]);
        let again = DashboardSettings::from_json_lenient(&s.to_json_pretty(0));
        assert_eq!(again, s);
    }

    #[test]
    fn bad_fields_fall_back_individually() {
        let s = DashboardSettings::from_json_lenient(
            r#"{"sessionQuietMinutes":1.5,"quietStartHour":99,"selectedOllamaModel":"$(rm)","ollamaHost":"u:p@h","rightOrder":["machine","bogus"],"layout":{"w":3}}"#,
        );
        assert_eq!(s.session_quiet_minutes, 60);
        assert_eq!(s.quiet_start_hour, 23);
        assert_eq!(s.selected_ollama_model, "");
        assert_eq!(s.ollama_host, "");
        assert_eq!(s.right_order, ["machine", "upstairs", "usage", "localAi", "media"]);
        assert!(s.extra.contains_key("layout"));
        assert_eq!(DashboardSettings::from_json_lenient("not json"), DashboardSettings::default());
    }

    #[test]
    fn ollama_host_normalization() {
        assert_eq!(normalize_ollama_host("localhost:11434"), "http://localhost:11434");
        assert_eq!(normalize_ollama_host("https://box"), "https://box");
        assert_eq!(normalize_ollama_host("http://h:70000"), "");
        assert_eq!(normalize_ollama_host("http://h/?x"), "");
    }

    #[test]
    fn quiet_hours_wrap_midnight() {
        let s = DashboardSettings { quiet_hours_enabled: true, ..Default::default() };
        assert!(s.in_quiet_hours(23) && s.in_quiet_hours(3) && !s.in_quiet_hours(8) && !s.in_quiet_hours(12));
    }

    #[test]
    fn prune_rules() {
        let mut s = DashboardSettings::default();
        s.attention_muted.insert("live".into(), 2000);
        s.attention_muted.insert("lapsed".into(), 500);
        s.attention_muted.insert("dismissed".into(), -1);
        for i in 0..70 {
            s.seen_changes.insert(format!("r{i}"), "f".into());
        }
        let p = s.pruned(1000);
        assert_eq!(p.attention_muted.len(), 2);
        assert_eq!(p.seen_changes.len(), MAX_SEEN_CHANGES);
        assert_eq!(p.seen_changes.keys().next().unwrap(), "r6");
    }
}
