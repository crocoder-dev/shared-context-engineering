#![allow(
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use super::observe::HookEvent;
use super::otlp::{
    ALLOWED_ATTRIBUTE_KEYS, METRIC_ACTIVE_TIME, METRIC_COST_USAGE, METRIC_TOKEN_USAGE,
};
use super::test_support::*;
use serde_json::json;

const OPUS: &str = "claude-opus-4-5";

fn run(h: &Harness, lines: &[String]) -> super::observe::Observation {
    h.observe(&HookEvent::UserPromptSubmit, 10);
    for line in lines {
        h.append_main(line);
    }
    h.observe(&HookEvent::Stop, 20)
}

fn cost_points(o: &super::observe::Observation) -> Vec<Point> {
    points_named(o.metrics.as_ref().expect("metrics"), METRIC_COST_USAGE)
}

fn coverage(point: &Point) -> String {
    string_attr(&point.attributes, "sce.cost.coverage").expect("coverage")
}

#[test]
fn metric_contract_names_units_dimensions_and_delta_temporality() {
    let h = Harness::new();
    let o = run(
        &h,
        &[simple_call(12, "r1", OPUS, (1000, 2000, 10_000, 4000))],
    );
    let request = o.metrics.as_ref().expect("metrics");

    let mut names: Vec<String> = points(request).iter().map(|p| p.metric.clone()).collect();
    names.sort();
    names.dedup();
    assert_eq!(
        names,
        [METRIC_ACTIVE_TIME, METRIC_COST_USAGE, METRIC_TOKEN_USAGE]
    );

    for point in points(request) {
        assert_eq!(point.temporality, 1, "delta");
        assert!(point.monotonic);
        assert_eq!(
            string_attr(&point.attributes, "session.id").as_deref(),
            Some(SESSION)
        );
        assert_eq!(
            string_attr(&point.attributes, "vcs.repository.url.full").as_deref(),
            Some(REPOSITORY)
        );
        for kv in &point.attributes {
            assert!(
                ALLOWED_ATTRIBUTE_KEYS.contains(&kv.key.as_str()),
                "{}",
                kv.key
            );
        }
    }
    let units: Vec<(String, String)> = {
        let mut u: Vec<_> = points(request)
            .iter()
            .map(|p| (p.metric.clone(), p.unit.clone()))
            .collect();
        u.sort();
        u.dedup();
        u
    };
    assert_eq!(
        units,
        [
            (METRIC_ACTIVE_TIME.to_string(), "s".to_string()),
            (METRIC_COST_USAGE.to_string(), "USD".to_string()),
            (METRIC_TOKEN_USAGE.to_string(), "tokens".to_string()),
        ]
    );

    let types: Vec<String> = points_named(request, METRIC_TOKEN_USAGE)
        .iter()
        .map(|p| string_attr(&p.attributes, "type").expect("type"))
        .collect();
    assert_eq!(types, ["input", "output", "cacheRead", "cacheCreation"]);
}

#[test]
fn only_cli_active_time_is_emitted_and_no_code_attribution_metrics() {
    let h = Harness::new();
    let o = run(&h, &[simple_call(12, "r1", OPUS, (1, 1, 1, 1))]);
    let request = o.metrics.as_ref().expect("metrics");
    let active = points_named(request, METRIC_ACTIVE_TIME);
    assert_eq!(active.len(), 1);
    assert_eq!(
        string_attr(&active[0].attributes, "type").as_deref(),
        Some("cli")
    );
    assert_eq!(active[0].value, 10.0, "turn ran from second 10 to 20");
    for point in points(request) {
        assert!(!point.metric.contains("lines_of_code"));
        assert!(!point.metric.contains("commit"));
        assert!(!point.metric.contains("code_edit_tool"));
    }
}

#[test]
fn complete_cost_matches_the_hand_computed_list_price_to_the_microdollar() {
    let h = Harness::new();
    let o = run(
        &h,
        &[simple_call(12, "r1", OPUS, (1000, 2000, 10_000, 4000))],
    );
    let cost = cost_points(&o);
    assert_eq!(cost.len(), 1);
    assert_eq!(coverage(&cost[0]), "complete");
    assert_eq!(
        string_attr(&cost[0].attributes, "sce.cost.basis").as_deref(),
        Some("list_price_estimate")
    );
    assert_eq!((cost[0].value * 1e6).round() as u64, 85_000);
}

#[test]
fn explicit_cache_breakdown_prices_one_hour_writes_at_the_long_rate() {
    let h = Harness::new();
    let usage = json!({
        "input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0,
        "cache_creation_input_tokens": 3_000_000,
        "cache_creation": {"ephemeral_5m_input_tokens": 1_000_000, "ephemeral_1h_input_tokens": 2_000_000},
    });
    let line = assistant_line(&Call {
        second: 12,
        request_id: "r1",
        model: OPUS,
        usage,
        text: "x",
    });
    let o = run(&h, &[line]);
    assert_eq!((cost_points(&o)[0].value * 1e6).round() as u64, 26_250_000);
}

#[test]
fn unknown_model_alone_emits_an_incomplete_zero_marker() {
    let h = Harness::new();
    let o = run(
        &h,
        &[simple_call(12, "r1", "claude-future-9", (100, 50, 0, 0))],
    );
    let cost = cost_points(&o);
    assert_eq!(cost.len(), 1);
    assert_eq!(coverage(&cost[0]), "incomplete");
    assert_eq!(cost[0].value, 0.0);
}

#[test]
fn mixed_known_and_unknown_models_travel_in_one_request_with_per_model_coverage() {
    let h = Harness::new();
    let o = run(
        &h,
        &[
            simple_call(12, "r1", OPUS, (1000, 0, 0, 0)),
            simple_call(13, "r2", "claude-future-9", (100, 50, 0, 0)),
        ],
    );
    let mut by_model: Vec<(String, String, u64)> = cost_points(&o)
        .iter()
        .map(|p| {
            (
                string_attr(&p.attributes, "model").expect("model"),
                coverage(p),
                (p.value * 1e6).round() as u64,
            )
        })
        .collect();
    by_model.sort();
    assert_eq!(
        by_model,
        [
            ("claude-future-9".to_string(), "incomplete".to_string(), 0),
            (OPUS.to_string(), "complete".to_string(), 5000),
        ]
    );
}

#[test]
fn missing_token_measurements_are_absent_and_make_cost_incomplete() {
    let h = Harness::new();
    let usage = json!({"input_tokens": 10, "output_tokens": 5});
    let line = assistant_line(&Call {
        second: 12,
        request_id: "r1",
        model: OPUS,
        usage,
        text: "x",
    });
    let o = run(&h, &[line]);
    let totals = token_totals(o.metrics.as_ref().expect("metrics"));
    assert_eq!(totals.len(), 2, "cache types stay absent: {totals:?}");
    let cost = cost_points(&o);
    assert_eq!(
        (coverage(&cost[0]), cost[0].value),
        ("incomplete".to_string(), 0.0)
    );
}

#[test]
fn multiple_models_and_turns_sum_per_model() {
    let h = Harness::new();
    let o = run(
        &h,
        &[
            user_line(11, "p1", "one"),
            simple_call(12, "r1", OPUS, (10, 1, 0, 0)),
            user_line(13, "p2", "two"),
            simple_call(14, "r2", OPUS, (20, 2, 0, 0)),
            simple_call(15, "r3", "claude-haiku-4-5", (30, 3, 0, 0)),
        ],
    );
    let totals = token_totals(o.metrics.as_ref().expect("metrics"));
    assert_eq!(totals[&(OPUS.to_string(), "input".to_string())], 30.0);
    assert_eq!(
        totals[&("claude-haiku-4-5".to_string(), "input".to_string())],
        30.0
    );
    assert_eq!(cost_points(&o).len(), 2);
}

#[test]
fn a_resumed_session_counts_only_usage_after_the_new_baseline() {
    let h = Harness::new();
    h.append_main(&simple_call(2, "old", OPUS, (999, 9, 0, 0)));
    let o = run(&h, &[simple_call(12, "r1", OPUS, (10, 1, 0, 0))]);
    assert_eq!(
        token_totals(o.metrics.as_ref().expect("metrics"))
            [&(OPUS.to_string(), "input".to_string())],
        10.0
    );
}

#[test]
fn an_empty_window_emits_no_metric_points() {
    let h = Harness::new();
    let o = run(&h, &[]);
    assert!(o.metrics.is_none());
}

#[test]
fn point_timestamps_chain_from_baseline_through_record_times() {
    let h = Harness::new();
    let first = run(&h, &[simple_call(12, "r1", OPUS, (1, 1, 1, 1))]);
    h.observe(&HookEvent::UserPromptSubmit, 30);
    h.append_main(&simple_call(32, "r2", OPUS, (1, 1, 1, 1)));
    let second = h.observe(&HookEvent::Stop, 33);

    let f = &points(first.metrics.as_ref().expect("metrics"))[0];
    let s = &points(second.metrics.as_ref().expect("metrics"))[0];
    assert_eq!((f.start_ns, f.time_ns), (ns(10), ns(12)));
    assert_eq!((s.start_ns, s.time_ns), (ns(12), ns(32)));
}

#[test]
fn active_time_is_the_union_of_turn_and_subagent_intervals() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.observe(
        &HookEvent::SubagentStart {
            agent_id: "a1".to_string(),
            agent_type: "Explore".to_string(),
        },
        12,
    );
    h.append_subagent("a1", &simple_call(14, "rs", OPUS, (1, 1, 1, 1)));
    let sub = h.observe(
        &HookEvent::SubagentStop {
            agent_id: "a1".to_string(),
        },
        15,
    );
    h.append_main(&simple_call(16, "rm", OPUS, (1, 1, 1, 1)));
    let main = h.observe(&HookEvent::Stop, 20);

    let active = |o: &super::observe::Observation| {
        points_named(o.metrics.as_ref().expect("metrics"), METRIC_ACTIVE_TIME)[0].value
    };
    assert_eq!(active(&sub), 3.0);
    assert_eq!(
        active(&main),
        7.0,
        "turn 10..20 minus the 12..15 already covered"
    );
}
