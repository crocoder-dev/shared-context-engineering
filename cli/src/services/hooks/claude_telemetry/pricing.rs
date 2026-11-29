//! Anthropic list-price cost estimation and billing-mode detection.
//!
//! Cost is a list-price estimate, never billed cost. Billing-mode detection
//! ports the environment-presence precedence of the Dash0 reference
//! implementation, `internal/source/claude/billing.go` in
//! <https://github.com/dash0hq/dash0-agent-plugin> at commit
//! `093fb794a98a04f935eb91d7865aac959cc35eb0` (Apache-2.0). Only environment
//! presence is consulted and no credential value is read; plan-backed
//! credentials resolve to `unknown` because the account file is not read.

use std::collections::BTreeMap;

use super::usage::TokenMeasurement;

pub const PRICE_TABLE_EFFECTIVE_DATE: &str = "2026-11-29";

const TOKENS_PER_PRICE_UNIT: u128 = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModelPrice {
    input_micro_usd_per_mtok: u64,
    output_micro_usd_per_mtok: u64,
}

impl ModelPrice {
    const fn per_mtok_usd(input_usd: u64, output_usd: u64) -> Self {
        Self {
            input_micro_usd_per_mtok: input_usd * 1_000_000,
            output_micro_usd_per_mtok: output_usd * 1_000_000,
        }
    }

    const fn cache_read(self) -> u64 {
        self.input_micro_usd_per_mtok / 10
    }

    const fn cache_write_5m(self) -> u64 {
        self.input_micro_usd_per_mtok / 4 * 5
    }

    const fn cache_write_1h(self) -> u64 {
        self.input_micro_usd_per_mtok * 2
    }
}

const PRICE_TABLE: &[(&str, ModelPrice)] = &[
    ("claude-haiku-4-5", ModelPrice::per_mtok_usd(1, 5)),
    ("claude-sonnet-4-5", ModelPrice::per_mtok_usd(3, 15)),
    ("claude-sonnet-4", ModelPrice::per_mtok_usd(3, 15)),
    ("claude-opus-4-5", ModelPrice::per_mtok_usd(5, 25)),
    ("claude-opus-4-1", ModelPrice::per_mtok_usd(15, 75)),
    ("claude-opus-4", ModelPrice::per_mtok_usd(15, 75)),
    ("claude-opus-5", ModelPrice::per_mtok_usd(5, 25)),
];

const ROUTING_PREFIXES: &[&str] = &[
    "us.anthropic.",
    "eu.anthropic.",
    "apac.anthropic.",
    "global.anthropic.",
    "anthropic.",
];

const CONTEXT_WINDOW_SUFFIX: &str = "[1m]";

pub fn normalize_model_id(raw: &str) -> String {
    let mut id = raw.trim().to_ascii_lowercase();
    if let Some(stripped) = id.strip_suffix(CONTEXT_WINDOW_SUFFIX) {
        id = stripped.to_string();
    }
    for prefix in ROUTING_PREFIXES {
        if let Some(stripped) = id.strip_prefix(prefix) {
            id = stripped.to_string();
            break;
        }
    }
    for suffix in ["-v1:0", "-v1"] {
        if let Some(stripped) = id.strip_suffix(suffix) {
            id = stripped.to_string();
            break;
        }
    }
    strip_date_suffix(&id).to_string()
}

fn strip_date_suffix(id: &str) -> &str {
    let is_date =
        |digits: &str| digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_digit());
    for separator in ['@', '-'] {
        if let Some((head, tail)) = id.rsplit_once(separator) {
            if is_date(tail) {
                return head;
            }
        }
    }
    id
}

pub fn price_for_model(raw_model: &str) -> Option<ModelPrice> {
    let normalized = normalize_model_id(raw_model);
    PRICE_TABLE
        .iter()
        .find(|(id, _)| *id == normalized)
        .map(|(_, price)| *price)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CostCoverage {
    Complete,
    Incomplete,
}

impl CostCoverage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Incomplete => "incomplete",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelCost {
    pub model: String,
    pub coverage: CostCoverage,
    pub micro_usd: u64,
}

pub fn estimate_cost(model: &str, usage: &TokenMeasurement) -> ModelCost {
    let incomplete = || ModelCost {
        model: model.to_string(),
        coverage: CostCoverage::Incomplete,
        micro_usd: 0,
    };
    let Some(price) = price_for_model(model) else {
        return incomplete();
    };
    let (Some(input), Some(output), Some(cache_read), Some(cache_creation)) = (
        usage.input,
        usage.output,
        usage.cache_read,
        usage.cache_creation,
    ) else {
        return incomplete();
    };

    let long_writes = usage.cache_creation_1h.unwrap_or(0);
    let short_breakdown = usage.cache_creation_5m.unwrap_or(0);
    let unsplit = cache_creation.saturating_sub(short_breakdown.saturating_add(long_writes));
    let short_writes = short_breakdown.saturating_add(unsplit);

    let scaled = u128::from(input) * u128::from(price.input_micro_usd_per_mtok)
        + u128::from(output) * u128::from(price.output_micro_usd_per_mtok)
        + u128::from(cache_read) * u128::from(price.cache_read())
        + u128::from(short_writes) * u128::from(price.cache_write_5m())
        + u128::from(long_writes) * u128::from(price.cache_write_1h());
    let micro_usd = (scaled + TOKENS_PER_PRICE_UNIT / 2) / TOKENS_PER_PRICE_UNIT;

    ModelCost {
        model: model.to_string(),
        coverage: CostCoverage::Complete,
        micro_usd: u64::try_from(micro_usd).unwrap_or(u64::MAX),
    }
}

pub fn estimate_costs(totals: &BTreeMap<String, TokenMeasurement>) -> Vec<ModelCost> {
    totals
        .iter()
        .map(|(model, usage)| estimate_cost(model, usage))
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BillingMode {
    Api,
    MeteredExternal,
    Unknown,
}

impl BillingMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::MeteredExternal => "metered_external",
            Self::Unknown => "unknown",
        }
    }
}

const PROVIDER_FLAGS: &[&str] = &[
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_VERTEX",
];

pub fn detect_billing_mode<F>(getenv: F) -> BillingMode
where
    F: Fn(&str) -> Option<String>,
{
    let present = |key: &str| getenv(key).is_some_and(|value| !value.is_empty());
    let truthy = |key: &str| {
        getenv(key).is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    };

    if PROVIDER_FLAGS.iter().any(|key| truthy(key)) || present("ANTHROPIC_AUTH_TOKEN") {
        return BillingMode::MeteredExternal;
    }
    if present("ANTHROPIC_API_KEY") {
        return BillingMode::Api;
    }
    if present("CLAUDE_CODE_OAUTH_TOKEN") {
        return BillingMode::Unknown;
    }
    if present("ANTHROPIC_PROFILE")
        || (present("ANTHROPIC_FEDERATION_RULE_ID") && present("ANTHROPIC_ORGANIZATION_ID"))
    {
        return BillingMode::MeteredExternal;
    }
    BillingMode::Unknown
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::Path;

    use super::super::usage::read_usage_window;
    use super::*;

    fn tokens(input: u64, output: u64, cache_read: u64, cache_creation: u64) -> TokenMeasurement {
        TokenMeasurement {
            input: Some(input),
            output: Some(output),
            cache_read: Some(cache_read),
            cache_creation: Some(cache_creation),
            ..TokenMeasurement::default()
        }
    }

    fn fixture_costs(name: &str) -> BTreeMap<String, ModelCost> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/services/hooks/claude_telemetry/fixtures")
            .join(name);
        let window = read_usage_window(&path, 0, &HashSet::new()).expect("fixture reads");
        estimate_costs(&window.totals_by_model())
            .into_iter()
            .map(|cost| (cost.model.clone(), cost))
            .collect()
    }

    fn complete(model: &str, micro_usd: u64) -> ModelCost {
        ModelCost {
            model: model.to_string(),
            coverage: CostCoverage::Complete,
            micro_usd,
        }
    }

    fn incomplete(model: &str) -> ModelCost {
        ModelCost {
            model: model.to_string(),
            coverage: CostCoverage::Incomplete,
            micro_usd: 0,
        }
    }

    #[test]
    fn list_prices_match_the_hand_computed_per_million_token_rates() {
        let one_million_each = tokens(1_000_000, 1_000_000, 1_000_000, 1_000_000);
        // haiku-4-5: $1 in + $5 out + $0.10 read + $1.25 write(5m)
        assert_eq!(
            estimate_cost("claude-haiku-4-5", &one_million_each),
            complete("claude-haiku-4-5", 7_350_000)
        );
        // opus-4-5: $5 + $25 + $0.50 + $6.25
        assert_eq!(
            estimate_cost("claude-opus-4-5", &one_million_each),
            complete("claude-opus-4-5", 36_750_000)
        );
        // sonnet-4-5: $3 + $15 + $0.30 + $3.75
        assert_eq!(
            estimate_cost("claude-sonnet-4-5", &one_million_each),
            complete("claude-sonnet-4-5", 22_050_000)
        );
        // opus-4-1: $15 + $75 + $1.50 + $18.75
        assert_eq!(
            estimate_cost("claude-opus-4-1", &one_million_each),
            complete("claude-opus-4-1", 110_250_000)
        );
    }

    #[test]
    fn multiple_models_across_turns_are_priced_per_model() {
        let costs = fixture_costs("model_change.jsonl");
        // haiku: 10*1 + 5*5 + 1000*0.1 + 100*1.25 = 260
        assert_eq!(costs["claude-haiku-4-5"], complete("claude-haiku-4-5", 260));
        // opus: 20*5 + 7*25 + 2000*0.5 + 200*6.25 = 2525
        assert_eq!(costs["claude-opus-4-5"], complete("claude-opus-4-5", 2_525));
    }

    #[test]
    fn replayed_history_is_priced_once() {
        let costs = fixture_costs("replayed_history.jsonl");
        // 3*5 + 1020*25 + 900200*0.5 + 5100*6.25 = 507_490
        assert_eq!(
            costs["claude-opus-4-5"],
            complete("claude-opus-4-5", 507_490)
        );
    }

    #[test]
    fn a_resumed_session_prices_only_the_window_after_the_checkpoint() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/services/hooks/claude_telemetry/fixtures/model_change.jsonl");
        let contents = std::fs::read_to_string(&path).expect("fixture");
        let second_prompt = contents
            .find(r#"{"type":"user","message":{"role":"user","content":"second"#)
            .expect("second prompt") as u64;
        let window = read_usage_window(&path, second_prompt, &HashSet::new()).expect("reads");
        let costs = estimate_costs(&window.totals_by_model());
        assert_eq!(costs, vec![complete("claude-opus-4-5", 2_525)]);
    }

    #[test]
    fn cache_creation_breakdown_is_priced_at_each_ttl_rate() {
        let costs = fixture_costs("multi_call_cache.jsonl");
        // 200*5 + 100*25 + 0 + 50*6.25 + 250*10 = 6312.5, rounded half up
        assert_eq!(costs["claude-opus-4-5"], complete("claude-opus-4-5", 6_313));
    }

    #[test]
    fn a_missing_cache_breakdown_prices_all_cache_creation_at_the_5m_rate() {
        let usage = tokens(0, 0, 0, 1_000);
        assert_eq!(
            estimate_cost("claude-opus-4-5", &usage),
            complete("claude-opus-4-5", 6_250)
        );
    }

    #[test]
    fn cache_creation_beyond_the_breakdown_is_priced_at_the_5m_rate() {
        let usage = TokenMeasurement {
            cache_creation_5m: Some(20),
            cache_creation_1h: Some(30),
            ..tokens(0, 0, 0, 100)
        };
        // (20 + 50 remainder) * 6.25 + 30 * 10 = 737.5, rounded half up
        assert_eq!(
            estimate_cost("claude-opus-4-5", &usage),
            complete("claude-opus-4-5", 738)
        );
    }

    #[test]
    fn a_breakdown_exceeding_the_total_never_underflows() {
        let usage = TokenMeasurement {
            cache_creation_5m: Some(60),
            cache_creation_1h: Some(100),
            ..tokens(0, 0, 0, 100)
        };
        // 60*6.25 + 100*10 = 1375
        assert_eq!(
            estimate_cost("claude-opus-4-5", &usage),
            complete("claude-opus-4-5", 1_375)
        );
    }

    #[test]
    fn rounding_is_half_up_to_the_microdollar() {
        // 1 token at $0.10/MTok read for haiku = 0.1 µ$ -> 0
        assert_eq!(
            estimate_cost("claude-haiku-4-5", &tokens(0, 0, 1, 0)).micro_usd,
            0
        );
        // 5 tokens = 0.5 µ$ -> 1
        assert_eq!(
            estimate_cost("claude-haiku-4-5", &tokens(0, 0, 5, 0)).micro_usd,
            1
        );
        // 4 tokens = 0.4 µ$ -> 0
        assert_eq!(
            estimate_cost("claude-haiku-4-5", &tokens(0, 0, 4, 0)).micro_usd,
            0
        );
    }

    #[test]
    fn an_unknown_model_alone_is_incomplete_with_a_zero_marker() {
        let costs = fixture_costs("unknown_model.jsonl");
        assert_eq!(costs["claude-future-9"], incomplete("claude-future-9"));
        assert_eq!(costs["unknown"], incomplete("unknown"));
    }

    #[test]
    fn known_and_unknown_models_are_classified_independently() {
        let mut totals = BTreeMap::new();
        totals.insert("claude-opus-4-5".to_string(), tokens(1_000, 100, 0, 0));
        totals.insert("claude-future-9".to_string(), tokens(1_000, 100, 0, 0));
        let costs = estimate_costs(&totals);
        assert_eq!(
            costs,
            vec![
                incomplete("claude-future-9"),
                // 1000*5 + 100*25 = 7500
                complete("claude-opus-4-5", 7_500),
            ]
        );
    }

    #[test]
    fn each_missing_token_measurement_makes_a_known_model_incomplete() {
        let full = tokens(1, 1, 1, 1);
        let cases = [
            TokenMeasurement {
                input: None,
                ..full.clone()
            },
            TokenMeasurement {
                output: None,
                ..full.clone()
            },
            TokenMeasurement {
                cache_read: None,
                ..full.clone()
            },
            TokenMeasurement {
                cache_creation: None,
                ..full.clone()
            },
            TokenMeasurement::default(),
        ];
        for usage in cases {
            assert_eq!(
                estimate_cost("claude-opus-4-5", &usage),
                incomplete("claude-opus-4-5"),
                "{usage:?}"
            );
        }
    }

    #[test]
    fn model_ids_normalize_across_provider_routing_dates_and_context_suffixes() {
        for raw in [
            "claude-opus-4-5",
            "CLAUDE-OPUS-4-5",
            "claude-opus-4-5-20251101",
            "claude-opus-4-5@20251101",
            "claude-opus-4-5[1m]",
            "anthropic.claude-opus-4-5-20251101-v1:0",
            "us.anthropic.claude-opus-4-5-20251101-v1:0",
            "  claude-opus-4-5  ",
        ] {
            assert_eq!(normalize_model_id(raw), "claude-opus-4-5", "{raw}");
            assert!(price_for_model(raw).is_some(), "{raw}");
        }
        assert_eq!(
            price_for_model("claude-opus-4-5"),
            price_for_model("claude-opus-5")
        );
    }

    #[test]
    fn near_miss_model_ids_do_not_match_a_different_price() {
        for raw in [
            "claude-opus-4-50",
            "claude-opus",
            "opus-4-5",
            "claude-opus-4-5-fast",
            "",
        ] {
            assert!(price_for_model(raw).is_none(), "{raw}");
        }
        assert_ne!(
            price_for_model("claude-opus-4"),
            price_for_model("claude-opus-4-5")
        );
    }

    #[test]
    fn coverage_labels_match_the_producer_contract() {
        assert_eq!(CostCoverage::Complete.as_str(), "complete");
        assert_eq!(CostCoverage::Incomplete.as_str(), "incomplete");
    }

    fn mode(vars: &[(&str, &str)]) -> BillingMode {
        detect_billing_mode(|key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_string())
        })
    }

    #[test]
    fn billing_mode_follows_the_auth_precedence() {
        assert_eq!(mode(&[]), BillingMode::Unknown);
        assert_eq!(mode(&[("ANTHROPIC_API_KEY", "k")]), BillingMode::Api);
        assert_eq!(
            mode(&[("ANTHROPIC_AUTH_TOKEN", "t")]),
            BillingMode::MeteredExternal
        );
        assert_eq!(
            mode(&[("ANTHROPIC_AUTH_TOKEN", "t"), ("ANTHROPIC_API_KEY", "k")]),
            BillingMode::MeteredExternal
        );
        assert_eq!(
            mode(&[("CLAUDE_CODE_USE_BEDROCK", "1"), ("ANTHROPIC_API_KEY", "k")]),
            BillingMode::MeteredExternal
        );
        assert_eq!(
            mode(&[("CLAUDE_CODE_OAUTH_TOKEN", "t"), ("ANTHROPIC_PROFILE", "p")]),
            BillingMode::Unknown
        );
        assert_eq!(
            mode(&[("ANTHROPIC_PROFILE", "p")]),
            BillingMode::MeteredExternal
        );
        assert_eq!(
            mode(&[
                ("ANTHROPIC_FEDERATION_RULE_ID", "r"),
                ("ANTHROPIC_ORGANIZATION_ID", "o")
            ]),
            BillingMode::MeteredExternal
        );
        assert_eq!(
            mode(&[("ANTHROPIC_FEDERATION_RULE_ID", "r")]),
            BillingMode::Unknown
        );
        assert_eq!(BillingMode::MeteredExternal.as_str(), "metered_external");
    }

    #[test]
    fn provider_flags_use_claude_codes_boolean_coercion() {
        for truthy in ["1", "true", "YES", " On "] {
            assert_eq!(
                mode(&[("CLAUDE_CODE_USE_VERTEX", truthy)]),
                BillingMode::MeteredExternal,
                "{truthy}"
            );
        }
        for falsy in ["0", "false", "", "no", "2"] {
            assert_eq!(
                mode(&[("CLAUDE_CODE_USE_VERTEX", falsy)]),
                BillingMode::Unknown,
                "{falsy}"
            );
        }
        assert_eq!(mode(&[("ANTHROPIC_API_KEY", "")]), BillingMode::Unknown);
    }
}
