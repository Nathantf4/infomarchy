//! `pricing.json` (bundled LiteLLM snapshot via `include_str!`) → per-model USD
//! per token; `estimate_value`, `value_summary`, `today_value_estimate`, and
//! `value_of`. Unpriced models are reported honestly, never guessed.

use std::collections::HashMap;
use std::sync::LazyLock;

use indexmap::IndexMap;
use infomarchy_core::redact::ui_string;
use infomarchy_core::usage::{TokenUsage, UsageValue};

/// The pricing table shipped with the original plugin.
pub const PRICING_JSON: &str = include_str!("../../../../pricing.json");

/// Per-token USD costs for a single model from `pricing.json`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelRate {
    pub input_cost_per_token: Option<f64>,
    pub output_cost_per_token: Option<f64>,
    pub cache_read_input_token_cost: Option<f64>,
    pub cache_creation_input_token_cost: Option<f64>,
    pub input_cost_per_token_above_200k_tokens: Option<f64>,
    pub output_cost_per_token_above_200k_tokens: Option<f64>,
    pub cache_read_input_token_cost_above_200k_tokens: Option<f64>,
    pub cache_creation_input_token_cost_above_200k_tokens: Option<f64>,
}

impl ModelRate {
    fn has_any(&self) -> bool {
        self.input_cost_per_token.is_some()
            || self.output_cost_per_token.is_some()
            || self.cache_read_input_token_cost.is_some()
            || self.cache_creation_input_token_cost.is_some()
            || self.input_cost_per_token_above_200k_tokens.is_some()
            || self.output_cost_per_token_above_200k_tokens.is_some()
            || self.cache_read_input_token_cost_above_200k_tokens.is_some()
            || self.cache_creation_input_token_cost_above_200k_tokens.is_some()
    }
}

fn non_neg_f64(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<f64> {
    obj.get(key)
        .and_then(|v| v.as_f64())
        .filter(|&n| n.is_finite() && n >= 0.0)
}

/// Parse a LiteLLM-format pricing JSON document (`{ "models": { ... } }`).
pub fn parse_pricing(text: &str) -> HashMap<String, ModelRate> {
    let mut table = HashMap::new();
    if text.len() > 512 * 1024 {
        return table;
    }
    let Ok(root) = serde_json::from_str::<serde_json::Value>(text) else {
        return table;
    };
    let Some(models) = root.get("models").and_then(|v| v.as_object()) else {
        return table;
    };
    for (key, val) in models {
        let Some(obj) = val.as_object() else {
            continue;
        };
        let rate = ModelRate {
            input_cost_per_token: non_neg_f64(obj, "input_cost_per_token"),
            output_cost_per_token: non_neg_f64(obj, "output_cost_per_token"),
            cache_read_input_token_cost: non_neg_f64(obj, "cache_read_input_token_cost"),
            cache_creation_input_token_cost: non_neg_f64(obj, "cache_creation_input_token_cost"),
            input_cost_per_token_above_200k_tokens: non_neg_f64(
                obj,
                "input_cost_per_token_above_200k_tokens",
            ),
            output_cost_per_token_above_200k_tokens: non_neg_f64(
                obj,
                "output_cost_per_token_above_200k_tokens",
            ),
            cache_read_input_token_cost_above_200k_tokens: non_neg_f64(
                obj,
                "cache_read_input_token_cost_above_200k_tokens",
            ),
            cache_creation_input_token_cost_above_200k_tokens: non_neg_f64(
                obj,
                "cache_creation_input_token_cost_above_200k_tokens",
            ),
        };
        if rate.has_any() {
            table.insert(key.clone(), rate);
        }
    }
    table
}

static BUNDLED_PRICING: LazyLock<HashMap<String, ModelRate>> =
    LazyLock::new(|| parse_pricing(PRICING_JSON));

/// Bundled pricing table loaded once from `pricing.json`.
pub fn load_pricing() -> &'static HashMap<String, ModelRate> {
    &BUNDLED_PRICING
}

/// Look up a model's rate: exact match first, then `anthropic/`, `openai/`,
/// `gemini/`, `xai/` prefixed. Returns `None` if unpriced (never guessed).
pub fn rate_for_model<'a>(
    model: &str,
    table: &'a HashMap<String, ModelRate>,
) -> Option<&'a ModelRate> {
    let name = model.trim();
    if name.is_empty() {
        return None;
    }
    if let Some(r) = table.get(name) {
        return Some(r);
    }
    for prefix in ["anthropic/", "openai/", "gemini/", "xai/"] {
        let key = format!("{prefix}{name}");
        if let Some(r) = table.get(&key) {
            return Some(r);
        }
    }
    None
}

/// Estimate USD cost of `usage` at `rate`. Returns `None` if `rate` is absent
/// or if any non-zero token class lacks a price in `rate` (never underprices).
pub fn estimate_value(usage: &TokenUsage, rate: Option<&ModelRate>) -> Option<f64> {
    let r = rate?;
    let context = usage
        .input_tokens
        .saturating_add(usage.cache_read_input_tokens)
        .saturating_add(usage.cache_creation_input_tokens);
    let above_200k = context > 200_000 && r.input_cost_per_token_above_200k_tokens.is_some();

    let pick = |base: Option<f64>, above: Option<f64>| {
        if above_200k { above.or(base) } else { base }
    };

    let parts = [
        (usage.input_tokens, pick(r.input_cost_per_token, r.input_cost_per_token_above_200k_tokens)),
        (usage.output_tokens, pick(r.output_cost_per_token, r.output_cost_per_token_above_200k_tokens)),
        (
            usage.cache_read_input_tokens,
            pick(r.cache_read_input_token_cost, r.cache_read_input_token_cost_above_200k_tokens),
        ),
        (
            usage.cache_creation_input_tokens,
            pick(
                r.cache_creation_input_token_cost,
                r.cache_creation_input_token_cost_above_200k_tokens,
            ),
        ),
    ];

    if parts.iter().any(|&(count, price)| count > 0 && price.is_none()) {
        return None;
    }
    Some(parts.iter().map(|&(count, price)| count as f64 * price.unwrap_or(0.0)).sum())
}

/// Detailed result of [`value_summary`], matching TS `valueSummary()`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValueSummary {
    pub value: Option<f64>,
    pub priced_tokens: u64,
    pub total_tokens: u64,
    pub unpriced: Vec<String>,
    pub totals: TokenUsage,
}

/// Aggregate a `{model: TokenUsage}` map into lifetime totals, priced share,
/// unpriced models (≤8), and estimated USD value (first 64 models).
pub fn value_summary(
    by_model: &IndexMap<String, TokenUsage>,
    table: &HashMap<String, ModelRate>,
) -> ValueSummary {
    let mut value = 0.0_f64;
    let mut priced_tokens = 0_u64;
    let mut total_tokens = 0_u64;
    let mut priced = false;
    let mut unpriced = Vec::new();
    let mut totals = TokenUsage::default();

    for (model, usage) in by_model.iter().take(64) {
        let tokens = usage.total();
        total_tokens = total_tokens.saturating_add(tokens);
        totals.add(usage);
        match estimate_value(usage, rate_for_model(model, table)) {
            Some(est) => {
                value += est;
                priced_tokens = priced_tokens.saturating_add(tokens);
                priced = true;
            }
            None => {
                if tokens > 0 && unpriced.len() < 8 {
                    unpriced.push(ui_string(model, 64));
                }
            }
        }
    }

    ValueSummary {
        value: priced.then_some(value),
        priced_tokens,
        total_tokens,
        unpriced,
        totals,
    }
}

/// Estimate today's USD value from `{model: today_tokens}` using each model's
/// blended lifetime $/token rate. Models without a lifetime record or price are
/// skipped, never guessed.
pub fn today_value_estimate(
    today_by_model: &IndexMap<String, u64>,
    lifetime_by_model: &IndexMap<String, TokenUsage>,
    table: &HashMap<String, ModelRate>,
) -> Option<f64> {
    let mut value = 0.0_f64;
    let mut priced = false;

    for (model, &today_tokens) in today_by_model.iter().take(64) {
        if today_tokens == 0 {
            continue;
        }
        let Some(lifetime) = lifetime_by_model.get(model) else {
            continue;
        };
        let lifetime_tokens = lifetime.total();
        if lifetime_tokens == 0 {
            continue;
        }
        let Some(lifetime_value) = estimate_value(lifetime, rate_for_model(model, table)) else {
            continue;
        };
        value += today_tokens as f64 * (lifetime_value / lifetime_tokens as f64);
        priced = true;
    }

    priced.then_some(value)
}

/// Value lifetime usage per model using the bundled pricing table.
pub fn value_of(models: &IndexMap<String, TokenUsage>) -> UsageValue {
    let summary = value_summary(models, load_pricing());
    UsageValue {
        lifetime: summary.value,
        today: None,
        priced_share: if summary.total_tokens > 0 {
            summary.priced_tokens as f64 / summary.total_tokens as f64
        } else {
            0.0
        },
        unpriced: summary.unpriced,
        totals: summary.totals,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_rate(input: f64, output: f64, cache_read: Option<f64>, cache_create: Option<f64>) -> ModelRate {
        ModelRate {
            input_cost_per_token: Some(input),
            output_cost_per_token: Some(output),
            cache_read_input_token_cost: cache_read,
            cache_creation_input_token_cost: cache_create,
            ..Default::default()
        }
    }

    // I8: bundled pricing.json loads >100 models, resolves plain and prefixed, rejects unknown
    #[test]
    fn bundled_pricing_loads_and_resolves() {
        let table = load_pricing();
        assert!(table.len() > 100, "expected >100 models, got {}", table.len());
        assert!(rate_for_model("claude-opus-5", table).is_some());
        assert!(rate_for_model("gpt-6-astra", table).is_some());
        assert!(rate_for_model("codex-auto-review", table).is_none());
        assert!(rate_for_model("", table).is_none());

        // Provider-prefix fallback
        let mut custom = HashMap::new();
        custom.insert("anthropic/custom-claude".into(), test_rate(1e-6, 2e-6, None, None));
        assert!(rate_for_model("custom-claude", &custom).is_some());
        assert!(rate_for_model("anthropic/custom-claude", &custom).is_some());
    }

    // I9: estimate_value exact sum, missing cache rate -> None, null rate -> None
    #[test]
    fn estimate_value_and_unpriced_fields() {
        let rate = test_rate(1e-6, 2e-6, Some(0.1e-6), None);
        let usage = TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 500_000,
            cache_read_input_tokens: 10_000_000,
            cache_creation_input_tokens: 0,
        };
        let v = estimate_value(&usage, Some(&rate)).unwrap();
        assert!((v - 3.0).abs() < 1e-9, "got {v}");

        // Non-zero cacheCreation with no rate -> unpriced (None), never underpriced
        let with_create = TokenUsage { cache_creation_input_tokens: 100, ..usage };
        assert!(estimate_value(&with_create, Some(&rate)).is_none());
        assert!(estimate_value(&usage, None).is_none());
    }

    #[test]
    fn estimate_value_above_200k_tier() {
        let rate = ModelRate {
            input_cost_per_token: Some(1e-6),
            output_cost_per_token: Some(2e-6),
            input_cost_per_token_above_200k_tokens: Some(3e-6),
            output_cost_per_token_above_200k_tokens: Some(4e-6),
            ..Default::default()
        };
        let under = TokenUsage { input_tokens: 100_000, output_tokens: 10_000, ..Default::default() };
        assert!((estimate_value(&under, Some(&rate)).unwrap() - 0.12).abs() < 1e-9);
        let over = TokenUsage { input_tokens: 300_000, output_tokens: 10_000, ..Default::default() };
        assert!((estimate_value(&over, Some(&rate)).unwrap() - 0.94).abs() < 1e-9);
    }

    // I10: value_summary aggregates priced and unpriced cleanly
    #[test]
    fn value_summary_tracks_priced_and_unpriced() {
        let mut table = HashMap::new();
        table.insert("m-priced".into(), test_rate(10e-6, 50e-6, None, None));
        let mut by_model = IndexMap::new();
        by_model.insert(
            "m-priced".into(),
            TokenUsage { input_tokens: 100_000, output_tokens: 10_000, ..Default::default() },
        );
        by_model.insert(
            "m-mystery".into(),
            TokenUsage { input_tokens: 50_000, output_tokens: 0, ..Default::default() },
        );
        let s = value_summary(&by_model, &table);
        assert!((s.value.unwrap() - 1.5).abs() < 1e-9);
        assert_eq!(s.priced_tokens, 110_000);
        assert_eq!(s.total_tokens, 160_000);
        assert_eq!(s.unpriced, vec!["m-mystery".to_string()]);

        // All unpriced -> value is None
        let mut only_unpriced = IndexMap::new();
        only_unpriced.insert(
            "m-mystery".into(),
            TokenUsage { input_tokens: 50_000, ..Default::default() },
        );
        let s2 = value_summary(&only_unpriced, &table);
        assert!(s2.value.is_none());
    }

    // I12: today_value_estimate uses blended lifetime $/token
    #[test]
    fn today_value_estimate_blended_rate() {
        let mut table = HashMap::new();
        table.insert("m".into(), test_rate(10e-6, 10e-6, None, None));
        let mut lifetime = IndexMap::new();
        lifetime.insert("m".into(), TokenUsage { input_tokens: 1_000_000, ..Default::default() });
        let mut today = IndexMap::new();
        today.insert("m".into(), 200_000);
        today.insert("unknown".into(), 500_000);
        let v = today_value_estimate(&today, &lifetime, &table).unwrap();
        assert!((v - 2.0).abs() < 1e-9);

        let mut only_unknown = IndexMap::new();
        only_unknown.insert("unknown".into(), 500_000);
        assert!(today_value_estimate(&only_unknown, &lifetime, &table).is_none());
    }
}
