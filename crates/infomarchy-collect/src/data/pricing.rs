//! `pricing.json` (bundled, `include_str!` of the repo copy) → per-model USD
//! per token; `UsageValue` computation (priced share, unpriced ids).

use infomarchy_core::usage::{TokenUsage, UsageValue};

/// The pricing table shipped with the original plugin.
pub const PRICING_JSON: &str = include_str!("../../../../pricing.json");

/// Value lifetime/today usage per model.
pub fn value_of(models: &indexmap::IndexMap<String, TokenUsage>) -> UsageValue {
    let mut v = UsageValue::default();
    for t in models.values() {
        v.totals.add(t);
    }
    v.unpriced = models.keys().cloned().collect();
    v
}
