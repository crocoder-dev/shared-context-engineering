//! Replay of scrubbed real Claude 2.1.329 sessions.
//!
//! Each directory under `fixtures/real/` holds a real session recorded with
//! native telemetry going to one local receiver and reconstructed telemetry to
//! another: the scrubbed main and subagent transcripts, the hook events with
//! the transcript length visible at each hook, and the native token totals the
//! receiver reported. Message text, tool input, and tool output were removed.

#![allow(clippy::float_cmp, clippy::cast_possible_truncation)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde_json::{json, Value};

use super::hook_support::{Fixture, Receiver, Reply, SESSION};
use super::test_support::{point_identities, points, points_named, spans, string_attr};

pub(super) struct Event {
    pub(super) payload: Value,
    main_lines: usize,
    agent_lines: BTreeMap<String, usize>,
}

pub(super) struct Capture {
    pub(super) name: String,
    pub(super) events: Vec<Event>,
    main: Vec<Value>,
    agents: BTreeMap<String, Vec<Value>>,
    pub(super) native_tokens: BTreeMap<(String, String), f64>,
}

fn real_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/services/hooks/claude_telemetry/fixtures/real")
}

fn read_lines(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .expect("fixture file")
        .lines()
        .map(|line| serde_json::from_str(line).expect("fixture line"))
        .collect()
}

pub(super) fn load(directory: &Path) -> Capture {
    let events = read_lines(&directory.join("events.jsonl"))
        .into_iter()
        .map(|value| Event {
            payload: value["payload"].clone(),
            main_lines: value["main_lines"].as_u64().expect("main_lines") as usize,
            agent_lines: value["agent_lines"]
                .as_object()
                .expect("agent_lines")
                .iter()
                .map(|(id, count)| (id.clone(), count.as_u64().expect("count") as usize))
                .collect(),
        })
        .collect();
    let mut agents = BTreeMap::new();
    if let Ok(entries) = fs::read_dir(directory.join("agents")) {
        for entry in entries.flatten() {
            let path = entry.path();
            let id = path
                .file_stem()
                .expect("stem")
                .to_string_lossy()
                .to_string();
            agents.insert(id, read_lines(&path));
        }
    }
    let expected: Value = serde_json::from_str(
        &fs::read_to_string(directory.join("expected.json")).expect("expected"),
    )
    .expect("expected json");
    let mut native_tokens = BTreeMap::new();
    for (model, types) in expected["native_tokens"].as_object().expect("tokens") {
        for (kind, value) in types.as_object().expect("types") {
            native_tokens.insert(
                (model.clone(), kind.clone()),
                value.as_f64().expect("number"),
            );
        }
    }
    Capture {
        name: directory
            .file_name()
            .expect("name")
            .to_string_lossy()
            .to_string(),
        events,
        main: read_lines(&directory.join("main.jsonl")),
        agents,
        native_tokens,
    }
}

fn captures() -> Vec<Capture> {
    let mut directories: Vec<PathBuf> = fs::read_dir(real_fixtures())
        .expect("real fixtures")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join("events.jsonl").exists())
        .collect();
    directories.sort();
    directories.iter().map(|path| load(path)).collect()
}

fn earliest(capture: &Capture) -> DateTime<Utc> {
    capture
        .main
        .iter()
        .chain(capture.agents.values().flatten())
        .filter_map(|record| record["timestamp"].as_str())
        .filter_map(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|time| time.with_timezone(&Utc))
        .min()
        .expect("timestamps")
}

fn shifted(records: &[Value], count: usize, delta: Duration) -> String {
    let mut text = String::new();
    for record in records.iter().take(count) {
        let mut record = record.clone();
        if let Some(time) = record["timestamp"]
            .as_str()
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        {
            let moved =
                (time.with_timezone(&Utc) + delta).to_rfc3339_opts(SecondsFormat::Millis, true);
            record["timestamp"] = json!(moved);
        }
        text.push_str(&record.to_string());
        text.push('\n');
    }
    text
}

pub(super) struct Replayed {
    pub(super) receiver: Receiver,
    pub(super) fixture: Fixture,
}

async fn replay(capture: &Capture) -> Replayed {
    replay_with(capture, Some("1"), |_, _, _| {}).await
}

/// Replays the capture; `before_event` receives the fixture, the zero-based
/// process index (one more per replayed `SessionEnd`), and the receiver.
pub(super) async fn replay_with(
    capture: &Capture,
    marker: Option<&str>,
    mut before_event: impl FnMut(&Fixture, usize, &Receiver),
) -> Replayed {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, marker);
    let mut process = 0_usize;
    let delta = Utc::now() + Duration::seconds(1) - earliest(capture);
    let agent_dir = fixture
        .transcript
        .parent()
        .expect("parent")
        .join(SESSION)
        .join("subagents");
    fs::create_dir_all(&agent_dir).expect("agent dir");

    for event in &capture.events {
        before_event(&fixture, process, &receiver);
        fs::write(
            &fixture.transcript,
            shifted(&capture.main, event.main_lines, delta),
        )
        .expect("main transcript");
        for (id, count) in &event.agent_lines {
            if let Some(records) = capture.agents.get(id) {
                fs::write(
                    agent_dir.join(format!("agent-{id}.jsonl")),
                    shifted(records, *count, delta),
                )
                .expect("agent transcript");
            }
        }
        let mut extra = event.payload.clone();
        let name = extra["hook_event_name"]
            .as_str()
            .expect("event")
            .to_string();
        if let Some(object) = extra.as_object_mut() {
            object.remove("hook_event_name");
            object.remove("session_id");
        }
        fixture.fire(&runtime, &name, extra).await;
        if name == "SessionEnd" {
            process += 1;
        }
    }
    Replayed { receiver, fixture }
}

fn event_count(capture: &Capture, name: &str) -> usize {
    capture
        .events
        .iter()
        .filter(|event| event.payload["hook_event_name"] == name)
        .count()
}

fn reconstructed_tokens(receiver: &Receiver) -> BTreeMap<(String, String), f64> {
    let mut totals: BTreeMap<(String, String), f64> = BTreeMap::new();
    for request in receiver.metrics() {
        for point in points_named(&request, "claude_code.token.usage") {
            let key = (
                string_attr(&point.attributes, "model").expect("model"),
                string_attr(&point.attributes, "type").expect("type"),
            );
            *totals.entry(key).or_default() += point.value;
        }
    }
    totals
}

#[test]
fn captures_exist_for_every_planned_scenario() {
    let names: Vec<String> = captures().into_iter().map(|capture| capture.name).collect();
    for expected in [
        "simple_prompt",
        "tools_multi_turn",
        "skill_routes",
        "parallel_subagents",
        "mcp_tool",
        "resumed_model_change",
        "interrupted_turn",
        "linked_worktree",
    ] {
        assert!(
            names.iter().any(|name| name == expected),
            "missing {expected}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconstructed_token_totals_equal_the_native_receiver_totals() {
    for capture in captures() {
        let replayed = replay(&capture).await;
        assert_eq!(
            reconstructed_tokens(&replayed.receiver),
            capture.native_tokens,
            "{}",
            capture.name
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_span_and_point_carries_session_and_repository_identity() {
    for capture in captures() {
        let replayed = replay(&capture).await;
        let repository = string_attr(
            &spans(&replayed.receiver.traces()[0])[0].attributes,
            "vcs.repository.url.full",
        )
        .expect("repository");
        assert!(!repository.is_empty());
        for request in replayed.receiver.traces() {
            for span in spans(&request) {
                assert_eq!(
                    string_attr(&span.attributes, "session.id").as_deref(),
                    Some(SESSION),
                    "{} {}",
                    capture.name,
                    span.name
                );
                assert_eq!(
                    string_attr(&span.attributes, "gen_ai.conversation.id").as_deref(),
                    Some(SESSION)
                );
                assert_eq!(
                    string_attr(&span.attributes, "vcs.repository.url.full").as_deref(),
                    Some(repository.as_str())
                );
            }
        }
        for request in replayed.receiver.metrics() {
            for point in points(&request) {
                assert_eq!(
                    string_attr(&point.attributes, "session.id").as_deref(),
                    Some(SESSION)
                );
                assert_eq!(
                    string_attr(&point.attributes, "vcs.repository.url.full").as_deref(),
                    Some(repository.as_str())
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn span_trees_match_the_observed_hook_events() {
    for capture in captures() {
        let replayed = replay(&capture).await;
        let all: Vec<_> = replayed.receiver.traces().iter().flat_map(spans).collect();
        let named = |prefix: &str| {
            all.iter()
                .filter(|span| span.name.starts_with(prefix))
                .count()
        };
        assert_eq!(
            named("claude_code.turn"),
            event_count(&capture, "UserPromptSubmit"),
            "{} turns",
            capture.name
        );
        assert_eq!(
            named("execute_tool"),
            event_count(&capture, "PreToolUse"),
            "{} tools",
            capture.name
        );
        assert_eq!(
            named("invoke_agent"),
            event_count(&capture, "SubagentStop"),
            "{} subagents",
            capture.name
        );
        for span in all.iter().filter(|span| span.name.starts_with("chat")) {
            assert_eq!(span.start_time_unix_nano, span.end_time_unix_nano);
        }
        assert!(
            !replayed.fixture.session_state_exists() || event_count(&capture, "SessionEnd") == 0
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emitted_metrics_follow_the_warehouse_contract() {
    for capture in captures() {
        let replayed = replay(&capture).await;
        for request in replayed.receiver.metrics() {
            for point in points(&request) {
                let kind = string_attr(&point.attributes, "type");
                match point.metric.as_str() {
                    "claude_code.token.usage" => {
                        assert_eq!(point.unit, "tokens");
                        assert!(matches!(
                            kind.as_deref(),
                            Some("input" | "output" | "cacheRead" | "cacheCreation")
                        ));
                        assert!(string_attr(&point.attributes, "model").is_some());
                    }
                    "claude_code.cost.usage" => {
                        assert_eq!(point.unit, "USD");
                        let coverage = string_attr(&point.attributes, "sce.cost.coverage");
                        assert!(matches!(
                            coverage.as_deref(),
                            Some("complete" | "incomplete")
                        ));
                        assert_eq!(
                            string_attr(&point.attributes, "sce.cost.basis").as_deref(),
                            Some("list_price_estimate")
                        );
                        if coverage.as_deref() == Some("incomplete") {
                            assert_eq!(point.value, 0.0);
                        }
                    }
                    "claude_code.active_time.total" => {
                        assert_eq!(kind.as_deref(), Some("cli"));
                    }
                    other => panic!("unexpected metric {other}"),
                }
                assert_eq!(point.temporality, 1);
                assert!(point.monotonic);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replayed_points_have_unique_identities_with_one_value_each() {
    for capture in captures() {
        let replayed = replay(&capture).await;
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        for request in replayed.receiver.metrics() {
            for identity in point_identities(&request) {
                if let Some(previous) =
                    seen.insert(identity.point_id.clone(), identity.record_hash.clone())
                {
                    assert_eq!(
                        previous, identity.record_hash,
                        "{} conflicting point",
                        capture.name
                    );
                    panic!("{} duplicate point {}", capture.name, identity.metric);
                }
            }
        }
    }
}
