use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::super::tests::{Fixture, ObservationRow};

const X1_SESSION: &str = "01a27a12-49b7-7b02-907f-5969e746c4df";
const X1_TURN: &str = "01a27a12-5305-74f1-8a28-4a1e51296e4e";
const X3_SESSION: &str = "01a27a12-b573-7830-9d6b-26d834be3287";
const X3_PARENT_TURN: &str = "01a27a12-bcca-7cd0-92f4-f023f081f5e6";
const X3_CHILD_THREAD: &str = "01a27a12-da21-7172-b278-a19320f430d9";
const X3_CHILD_TURN: &str = "01a27a12-da39-7113-80f0-f36a1f84578a";
const X4_SESSION: &str = "01a27a12-b576-78e2-9032-2d1ea3c11bb6";
const X4_TURN: &str = "01a27a12-bc00-76a3-9f30-4eb23c91f1d9";
const X4_REQUEST: &str = "60912408-3304-47e8-8b42-d4a1491aab64";
const X6_COMPACTION_REQUEST: &str = "073c47a2-c369-4492-8ac0-d0deefbc1381";
const X7B_SESSION: &str = "01a27a14-a7e9-79a2-9e33-9726d39b062a";
const X7B_REQUEST: &str = "8dc53416-00cd-4828-9675-26de996089da";
const X7B_ERROR: &str = "stream disconnected before completion: idle timeout waiting for SSE";

fn cx_e34_hook_payloads(run: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/services/hooks/fixtures/codex/cx-e34.jsonl");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} should be readable: {error}", path.display()));
    let source = format!("codex-hook:{run}");
    let mut lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("CX-E34 line should be JSON"))
        .filter(|line| line["source"] == source.as_str())
        .collect();
    assert!(!lines.is_empty(), "CX-E34 fixture has no {source} lines");
    lines.sort_by_key(|line| line["seq"].as_u64().expect("CX-E34 line should carry seq"));
    lines
        .into_iter()
        .map(|mut line| line["payload"].take())
        .collect()
}

async fn replay(fixture: &Fixture, payloads: &[Value]) {
    for payload in payloads {
        let _ = fixture.dispatch(payload).await;
    }
}

const EXECUTION_TYPES: [&str; 5] = [
    "turn_started",
    "turn_ended",
    "request_started",
    "request_ended",
    "request_turn_linked",
];

fn execution_rows(rows: Vec<ObservationRow>) -> Vec<ObservationRow> {
    rows.into_iter()
        .filter(|row| EXECUTION_TYPES.contains(&row.payload["type"].as_str().unwrap()))
        .collect()
}

fn of_type<'a>(rows: &'a [ObservationRow], kind: &str) -> Vec<&'a ObservationRow> {
    rows.iter()
        .filter(|row| row.payload["type"] == kind)
        .collect()
}

fn logical_requests(rows: &[ObservationRow]) -> BTreeSet<(String, String)> {
    rows.iter()
        .filter_map(|row| row.payload.get("request"))
        .map(|request| {
            (
                request["thread_id"].as_str().unwrap().to_owned(),
                request["request_id"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn attempts(rows: &[ObservationRow]) -> BTreeSet<String> {
    rows.iter()
        .filter_map(|row| row.payload.get("request"))
        .map(Value::to_string)
        .collect()
}

fn turn(thread_id: &str, turn_id: &str) -> Value {
    json!({"harness": "codex", "thread_id": thread_id, "turn_id": turn_id})
}

#[tokio::test(flavor = "multi_thread")]
async fn x7b_retries_store_one_logical_request_with_three_failed_attempts_and_replay_adds_nothing()
{
    let fixture = Fixture::new().await;
    let payloads = cx_e34_hook_payloads("X7b");

    replay(&fixture, &payloads).await;
    let first = execution_rows(fixture.observations().await);

    let ended = of_type(&first, "request_ended");
    assert_eq!(ended.len(), 3);
    let attempt_numbers: BTreeSet<u64> = ended
        .iter()
        .map(|row| row.payload["request"]["attempt_number"].as_u64().unwrap())
        .collect();
    assert_eq!(attempt_numbers, BTreeSet::from([1, 2, 3]));
    for row in &ended {
        assert_eq!(row.payload["request"]["request_id"], X7B_REQUEST);
        assert_eq!(row.payload["request"]["thread_id"], X7B_SESSION);
        assert_eq!(row.payload["outcome"], "failed");
        assert_eq!(row.payload["error"], X7B_ERROR);
        assert_eq!(row.payload["usage"], json!({"state": "unreported"}));
        assert!(row.payload.get("response_id").is_none(), "{}", row.payload);
    }
    assert_eq!(
        logical_requests(&first),
        BTreeSet::from([(X7B_SESSION.to_owned(), X7B_REQUEST.to_owned())])
    );
    assert_eq!(attempts(&first).len(), 3);
    assert!(
        of_type(&first, "turn_ended").is_empty(),
        "a failed turn emits no Stop, so no turn_ended may be stored"
    );

    replay(&fixture, &payloads).await;
    let second = execution_rows(fixture.observations().await);

    assert_eq!(second.len(), first.len());
    assert_eq!(logical_requests(&second), logical_requests(&first));
    assert_eq!(attempts(&second), attempts(&first));
}

#[tokio::test(flavor = "multi_thread")]
async fn x1_links_every_request_attempt_to_its_single_top_level_turn() {
    let fixture = Fixture::new().await;

    replay(&fixture, &cx_e34_hook_payloads("X1")).await;
    let rows = fixture.observations().await;

    let started_turns = of_type(&rows, "turn_started");
    assert_eq!(started_turns.len(), 1);
    assert_eq!(started_turns[0].agent_id, None);
    assert_eq!(started_turns[0].payload["turn"], turn(X1_SESSION, X1_TURN));

    assert_eq!(
        logical_requests(&rows),
        BTreeSet::from([
            (
                X1_SESSION.to_owned(),
                "037a54cb-b20b-4db3-9568-94e1ff97910b".to_owned()
            ),
            (
                X1_SESSION.to_owned(),
                "660616e0-c221-4063-ab10-a284359b8854".to_owned()
            ),
            (
                X1_SESSION.to_owned(),
                "9dcea7d9-f143-4dcd-ae13-a1a9446f3ed5".to_owned()
            ),
        ])
    );
    assert_eq!(attempts(&rows).len(), 3);
    assert_eq!(of_type(&rows, "request_ended").len(), 3);

    let links = of_type(&rows, "request_turn_linked");
    assert_eq!(links.len(), attempts(&rows).len());
    for link in &links {
        assert_eq!(link.payload["turn"], turn(X1_SESSION, X1_TURN));
        assert_eq!(link.agent_id, None);
    }
    let linked_attempts: BTreeSet<String> = links
        .iter()
        .map(|link| link.payload["request"].to_string())
        .collect();
    assert_eq!(linked_attempts, attempts(&rows));

    let first_end = of_type(&rows, "request_ended")
        .into_iter()
        .find(|row| row.payload["request"]["request_id"] == "9dcea7d9-f143-4dcd-ae13-a1a9446f3ed5")
        .expect("the first X1 request has an end");
    assert_eq!(first_end.payload["outcome"], "completed");
    assert_eq!(
        first_end.payload["usage"],
        json!({
            "state": "final",
            "input_tokens": 12010,
            "output_tokens": 82,
            "cache_read_tokens": 9472,
            "cache_write_tokens": 0,
            "reasoning_tokens": 0,
            "total_tokens": 12092
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn x4_cancelled_and_x7b_failed_attempts_store_different_outcomes() {
    let fixture = Fixture::new().await;

    replay(&fixture, &cx_e34_hook_payloads("X4")).await;
    replay(&fixture, &cx_e34_hook_payloads("X7b")).await;
    let rows = fixture.observations().await;

    let outcome_of = |request_id: &str| -> BTreeSet<String> {
        of_type(&rows, "request_ended")
            .into_iter()
            .filter(|row| row.payload["request"]["request_id"] == request_id)
            .map(|row| row.payload["outcome"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        outcome_of(X4_REQUEST),
        BTreeSet::from(["cancelled".to_owned()])
    );
    assert_eq!(
        outcome_of(X7B_REQUEST),
        BTreeSet::from(["failed".to_owned()])
    );

    let x4_end = of_type(&rows, "request_ended")
        .into_iter()
        .find(|row| row.payload["request"]["request_id"] == X4_REQUEST)
        .unwrap();
    assert_eq!(x4_end.payload["usage"], json!({"state": "unreported"}));
    assert!(x4_end.payload.get("error").is_none(), "{}", x4_end.payload);

    let turn_ends: Vec<&Value> = of_type(&rows, "turn_ended")
        .into_iter()
        .map(|row| &row.payload)
        .collect();
    assert_eq!(
        turn_ends,
        vec![
            &json!({"type": "turn_ended", "turn": turn(X4_SESSION, X4_TURN), "outcome": "interrupted"})
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn truncated_x1_request_start_without_end_stores_no_end_row() {
    let fixture = Fixture::new().await;
    let payloads = cx_e34_hook_payloads("X1");
    let first_pre_request = payloads
        .iter()
        .position(|payload| payload["hook_event_name"] == "PreModelRequest")
        .expect("X1 has a PreModelRequest");

    replay(&fixture, &payloads[..=first_pre_request]).await;
    let rows = fixture.observations().await;

    assert_eq!(of_type(&rows, "turn_started").len(), 1);
    assert_eq!(of_type(&rows, "request_started").len(), 1);
    assert!(of_type(&rows, "request_ended").is_empty());
    assert!(of_type(&rows, "turn_ended").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn x6_compaction_request_keeps_the_native_kind() {
    let fixture = Fixture::new().await;

    replay(&fixture, &cx_e34_hook_payloads("X6")).await;
    let rows = fixture.observations().await;

    let kinds: BTreeSet<(String, String, String)> = rows
        .iter()
        .filter(|row| row.payload.get("kind").is_some())
        .map(|row| {
            (
                row.payload["request"]["request_id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                row.payload["type"].as_str().unwrap().to_owned(),
                row.payload["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let compaction: BTreeSet<_> = kinds
        .iter()
        .filter(|(_, _, kind)| kind == "foreground_compaction")
        .cloned()
        .collect();
    assert_eq!(
        compaction,
        BTreeSet::from([
            (
                X6_COMPACTION_REQUEST.to_owned(),
                "request_ended".to_owned(),
                "foreground_compaction".to_owned()
            ),
            (
                X6_COMPACTION_REQUEST.to_owned(),
                "request_started".to_owned(),
                "foreground_compaction".to_owned()
            ),
        ])
    );
    assert!(kinds
        .iter()
        .filter(|(request, _, _)| request != X6_COMPACTION_REQUEST)
        .all(|(_, _, kind)| kind == "sampling"));
    assert_eq!(logical_requests(&rows).len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn x3_child_requests_keep_child_identity_and_start_no_turn() {
    let fixture = Fixture::new().await;

    replay(&fixture, &cx_e34_hook_payloads("X3")).await;
    let rows = execution_rows(fixture.observations().await);

    let child_rows: Vec<&ObservationRow> = rows
        .iter()
        .filter(|row| row.agent_id.as_deref() == Some(X3_CHILD_THREAD))
        .collect();
    let child_requests: BTreeSet<(String, String)> = child_rows
        .iter()
        .map(|row| {
            (
                row.payload["request"]["thread_id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                row.payload["request"]["request_id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!(
        child_requests,
        BTreeSet::from([
            (
                X3_CHILD_THREAD.to_owned(),
                "59f3e7fb-df15-4216-bcdc-a67f98e0c9f0".to_owned()
            ),
            (
                X3_CHILD_THREAD.to_owned(),
                "ff3dc159-2497-479b-a7ba-0c64ebdaaa4b".to_owned()
            ),
        ])
    );
    for row in &child_rows {
        assert_eq!(row.session_id, format!("cx_{X3_SESSION}"));
        assert_eq!(row.harness, "codex");
    }
    let child_links = child_rows
        .iter()
        .filter(|row| row.payload["type"] == "request_turn_linked")
        .collect::<Vec<_>>();
    assert_eq!(child_links.len(), 2);
    for link in child_links {
        assert_eq!(link.payload["turn"], turn(X3_CHILD_THREAD, X3_CHILD_TURN));
    }

    let started_turns = of_type(&rows, "turn_started");
    assert_eq!(started_turns.len(), 1);
    assert_eq!(started_turns[0].agent_id, None);
    assert_eq!(
        started_turns[0].payload["turn"],
        turn(X3_SESSION, X3_PARENT_TURN)
    );
}
