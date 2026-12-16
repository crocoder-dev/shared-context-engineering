use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::execution::OBSERVATION_WRITE_FAILED_EVENT;
use super::lifecycle::SUBAGENT_RESPONSE_WRITE_FAILED_EVENT;
use super::tests::{Fixture, ObservationRow, PartRow};

const E18_SESSION: &str = "01a27106-c3c2-7b30-9715-0707d1a4e2f3";
const E18_CHILD_AGENT: &str = "01a27106-de2b-75a3-8133-ca4b71cc8f9f";
const E18_CHILD_TURN: &str = "01a27106-de3f-7683-9eb6-5d9ea17c5118";
const E20_SESSION: &str = "01a27108-df05-7aa2-82d5-bd7fd4f9ecbc";
const E20_COMPACTION_TURN: &str = "01a2710a-4c09-7891-8e55-6fe11a6ffacf";
const E23_RESUMED_SESSION: &str = "01a27106-345a-7f03-bcac-ece7b25e8f0f";
const E23_FORKED_SESSION: &str = "01a27107-68f7-74c3-b8c8-fb716aa39fa9";
const E28_SANDBOX_SESSION: &str = "01a2710f-6202-7180-a3f9-737fcd7a31da";
const E28_MCP_SESSION: &str = "01a27102-2edb-7140-87fc-0039ec070ff7";

const LIFECYCLE_HOOKS: [&str; 7] = [
    "SessionStart",
    "SessionEnd",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "PermissionRequest",
];

const LIFECYCLE_TYPES: [&str; 7] = [
    "session_started",
    "session_ended",
    "subagent_started",
    "subagent_ended",
    "compaction_started",
    "compaction_ended",
    "permission_requested",
];

type Summary = (String, Option<String>, String, Value);

fn hook_payloads(experiment: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "src/services/hooks/fixtures/codex/{experiment}.jsonl"
    ));
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} should be readable: {error}", path.display()));
    let payloads: Vec<Value> = text
        .lines()
        .map(|line| {
            let mut line: Value = serde_json::from_str(line).expect("fixture line should be JSON");
            line["payload"].take()
        })
        .collect();
    assert!(
        !payloads.is_empty(),
        "{experiment} fixture has no hook lines"
    );
    payloads
}

fn hook_payload(experiment: &str, hook_event_name: &str) -> Value {
    hook_payloads(experiment)
        .into_iter()
        .find(|payload| payload["hook_event_name"] == hook_event_name)
        .unwrap_or_else(|| panic!("{experiment} has a {hook_event_name} payload"))
}

fn with_field(mut payload: Value, field: &str, value: Option<&Value>) -> Value {
    match value {
        None => {
            payload.as_object_mut().unwrap().remove(field);
        }
        Some(value) => payload[field] = value.clone(),
    }
    payload
}

async fn replay(fixture: &Fixture, payloads: &[Value]) {
    for payload in payloads {
        let _ = fixture.dispatch(payload).await;
    }
}

async fn lifecycle_summaries(fixture: &Fixture) -> Vec<Summary> {
    fixture
        .observations()
        .await
        .iter()
        .filter(|row| LIFECYCLE_TYPES.contains(&row.payload["type"].as_str().unwrap()))
        .map(summary)
        .collect()
}

fn summary(row: &ObservationRow) -> Summary {
    (
        row.session_id.clone(),
        row.agent_id.clone(),
        row.harness.clone(),
        row.payload.clone(),
    )
}

fn root(session: &str, payload: Value) -> Summary {
    (format!("cx_{session}"), None, "codex".to_owned(), payload)
}

fn child(payload: Value) -> Summary {
    (
        format!("cx_{E18_SESSION}"),
        Some(E18_CHILD_AGENT.to_owned()),
        "codex".to_owned(),
        payload,
    )
}

fn child_turn() -> Value {
    json!({"harness": "codex", "thread_id": E18_CHILD_AGENT, "turn_id": E18_CHILD_TURN})
}

fn count_prefixed(ids: &[String], prefix: &str) -> usize {
    ids.iter().filter(|id| id.starts_with(prefix)).count()
}

#[tokio::test(flavor = "multi_thread")]
async fn cx_e18_replays_store_subagent_lifecycle_and_response_once_with_native_identity() {
    let fixture = Fixture::new().await;
    let payloads = hook_payloads("cx-e18");

    replay(&fixture, &payloads).await;
    let first = fixture.observation_ids().await;

    assert_eq!(
        lifecycle_summaries(&fixture).await,
        vec![
            root(
                E18_SESSION,
                json!({"type": "session_started", "source": "startup", "model_id": "gpt-6-luna"})
            ),
            child(
                json!({"type": "subagent_started", "agent_type": "default", "turn": child_turn()})
            ),
            child(json!({"type": "subagent_ended", "agent_type": "default", "turn": child_turn()})),
            root(
                E18_SESSION,
                json!({"type": "session_ended", "reason": "other"})
            ),
        ]
    );
    assert_eq!(
        fixture.subagent_parts().await,
        vec![PartRow {
            session_id: format!("cx_{E18_SESSION}"),
            message_id: format!("cx:subagent:{E18_CHILD_AGENT}:{E18_CHILD_TURN}"),
            role: "assistant".to_owned(),
            part_type: "text".to_owned(),
            text: "hello".to_owned(),
            tool_call_id: None,
            agent_id: Some(E18_CHILD_AGENT.to_owned()),
            agent_type: Some("default".to_owned()),
        }]
    );
    assert_eq!(fixture.subagent_message_count().await, 1);
    assert_eq!(count_prefixed(&first, "life-"), 2);
    assert!(count_prefixed(&first, "exec-") > 0);

    replay(&fixture, &payloads).await;
    let second = fixture.observation_ids().await;

    assert_eq!(count_prefixed(&second, "life-"), 2);
    assert_eq!(
        count_prefixed(&second, "exec-"),
        count_prefixed(&first, "exec-")
    );
    assert_eq!(fixture.subagent_message_count().await, 1);
    assert_eq!(fixture.subagent_parts().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn fixture_lifecycle_hooks_store_mapped_rows_and_return_no_output() {
    let e20_turn =
        json!({"harness": "codex", "thread_id": E20_SESSION, "turn_id": E20_COMPACTION_TURN});
    let cases = [
        (
            "cx-e20",
            vec![
                root(
                    E20_SESSION,
                    json!({"type": "compaction_started", "trigger": "manual", "turn": e20_turn}),
                ),
                root(
                    E20_SESSION,
                    json!({"type": "compaction_ended", "trigger": "manual", "turn": e20_turn}),
                ),
                root(
                    E20_SESSION,
                    json!({"type": "session_started", "source": "compact", "model_id": "gpt-5.6-luna"}),
                ),
            ],
        ),
        (
            "cx-e23",
            vec![
                root(
                    E23_RESUMED_SESSION,
                    json!({"type": "session_started", "source": "resume", "model_id": "gpt-6-luna"}),
                ),
                root(
                    E23_RESUMED_SESSION,
                    json!({"type": "session_ended", "reason": "other"}),
                ),
                root(
                    E23_FORKED_SESSION,
                    json!({"type": "session_started", "source": "fork", "model_id": "gpt-6-luna"}),
                ),
            ],
        ),
        (
            "cx-e28",
            vec![
                root(
                    E28_SANDBOX_SESSION,
                    json!({"type": "permission_requested", "tool_name": "Bash", "permission_mode": "default"}),
                ),
                root(
                    E28_MCP_SESSION,
                    json!({"type": "permission_requested", "tool_name": "mcp__lab__lab_ok", "permission_mode": "bypassPermissions"}),
                ),
            ],
        ),
    ];

    for (experiment, expected) in cases {
        let fixture = Fixture::new().await;
        for payload in hook_payloads(experiment) {
            let output = fixture.dispatch(&payload).await;
            let hook = payload["hook_event_name"].as_str().unwrap();
            if LIFECYCLE_HOOKS.contains(&hook) {
                assert_eq!(output.unwrap(), "", "{experiment} {hook}");
            }
        }

        assert_eq!(
            lifecycle_summaries(&fixture).await,
            expected,
            "{experiment}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn subagent_stop_without_response_text_or_turn_id_stores_the_observation_and_no_part() {
    let ended = json!({"type": "subagent_ended", "agent_type": "default", "turn": child_turn()});
    let ended_without_turn = json!({"type": "subagent_ended", "agent_type": "default"});
    let cases = [
        ("last_assistant_message", None, &ended),
        ("last_assistant_message", Some(Value::Null), &ended),
        ("last_assistant_message", Some(json!("")), &ended),
        ("last_assistant_message", Some(json!(" \n\t")), &ended),
        ("turn_id", None, &ended_without_turn),
        ("turn_id", Some(json!("")), &ended_without_turn),
        ("turn_id", Some(json!("   ")), &ended_without_turn),
    ];
    for (field, value, expected) in cases {
        let fixture = Fixture::new().await;
        let payload = with_field(
            hook_payload("cx-e18", "SubagentStop"),
            field,
            value.as_ref(),
        );

        assert_eq!(
            fixture.dispatch(&payload).await.unwrap(),
            "",
            "{field} {value:?}"
        );

        assert_eq!(
            lifecycle_summaries(&fixture).await,
            vec![child(expected.clone())],
            "{field} {value:?}"
        );
        assert_eq!(
            fixture.subagent_message_count().await,
            0,
            "{field} {value:?}"
        );
        assert!(
            fixture.subagent_parts().await.is_empty(),
            "{field} {value:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn subagent_response_without_agent_type_stores_no_agent_type_metadata() {
    let fixture = Fixture::new().await;
    let payload = with_field(hook_payload("cx-e18", "SubagentStop"), "agent_type", None);

    fixture.dispatch(&payload).await.unwrap();

    let parts = fixture.subagent_parts().await;
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].agent_id.as_deref(), Some(E18_CHILD_AGENT));
    assert_eq!(parts[0].agent_type, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_subagent_response_insert_is_logged_and_keeps_the_observation() {
    let fixture = Fixture::new().await;
    fixture
        .db()
        .await
        .execute("DROP TABLE parts", ())
        .await
        .expect("drop parts");

    assert_eq!(
        fixture
            .dispatch(&hook_payload("cx-e18", "SubagentStop"))
            .await
            .unwrap(),
        ""
    );

    assert_eq!(fixture.events(), vec![SUBAGENT_RESPONSE_WRITE_FAILED_EVENT]);
    assert_eq!(fixture.subagent_message_count().await, 0);
    assert_eq!(
        fixture
            .observations()
            .await
            .into_iter()
            .map(|row| row.payload["type"].clone())
            .collect::<Vec<_>>(),
        vec![json!("subagent_ended")]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_hook_without_required_identity_fails_before_the_database_opens() {
    let blank = json!("   ");
    let empty = json!("");
    let mut cases = vec![
        ("cx-e18", "SessionStart", "session_id", None),
        ("cx-e18", "SessionEnd", "session_id", None),
        ("cx-e20", "PreCompact", "session_id", None),
        ("cx-e28", "PermissionRequest", "tool_name", None),
    ];
    for hook in ["SubagentStart", "SubagentStop"] {
        for value in [None, Some(&empty), Some(&blank)] {
            cases.push(("cx-e18", hook, "agent_id", value));
        }
    }
    for (experiment, hook, field, value) in cases {
        let fixture = Fixture::new().await;
        let payload = with_field(hook_payload(experiment, hook), field, value);

        let error = fixture
            .dispatch_with_unavailable_db(&payload)
            .await
            .unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("Invalid Codex {hook} payload: field '{field}' must be a non-empty string."),
            "{hook} {value:?}"
        );
        fixture.dispatch(&payload).await.unwrap_err();
        assert!(fixture.observations().await.is_empty(), "{hook} {value:?}");
        assert_eq!(
            fixture.subagent_message_count().await,
            0,
            "{hook} {value:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_hooks_with_only_required_fields_store_no_optional_field() {
    let fixture = Fixture::new().await;
    let session = json!(E18_SESSION);
    let agent = json!(E18_CHILD_AGENT);
    let payloads = [
        json!({"hook_event_name": "SessionStart", "session_id": session}),
        json!({"hook_event_name": "SessionEnd", "session_id": session}),
        json!({"hook_event_name": "SubagentStart", "session_id": session, "agent_id": agent}),
        json!({"hook_event_name": "SubagentStop", "session_id": session, "agent_id": agent, "turn_id": " "}),
        json!({"hook_event_name": "PreCompact", "session_id": session}),
        json!({"hook_event_name": "PostCompact", "session_id": session, "turn_id": ""}),
        json!({"hook_event_name": "PermissionRequest", "session_id": session, "tool_name": "Bash", "tool_use_id": "call_1"}),
    ];

    for payload in &payloads {
        assert_eq!(fixture.dispatch(payload).await.unwrap(), "", "{payload}");
    }

    assert_eq!(
        fixture
            .observations()
            .await
            .into_iter()
            .map(|row| row.payload)
            .collect::<Vec<_>>(),
        vec![
            json!({"type": "session_started"}),
            json!({"type": "session_ended"}),
            json!({"type": "subagent_started"}),
            json!({"type": "subagent_ended"}),
            json!({"type": "compaction_started"}),
            json!({"type": "compaction_ended"}),
            json!({"type": "permission_requested", "tool_name": "Bash"}),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn child_compaction_turn_uses_the_native_agent_thread() {
    let fixture = Fixture::new().await;

    fixture
        .dispatch(&json!({
            "hook_event_name": "PostCompact",
            "session_id": E18_SESSION,
            "agent_id": E18_CHILD_AGENT,
            "turn_id": E18_CHILD_TURN,
            "trigger": "auto"
        }))
        .await
        .unwrap();

    assert_eq!(
        lifecycle_summaries(&fixture).await,
        vec![child(
            json!({"type": "compaction_ended", "trigger": "auto", "turn": child_turn()})
        )]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_lifecycle_insert_is_logged_and_fails_open() {
    let fixture = Fixture::new().await;
    fixture
        .db()
        .await
        .execute("DROP TABLE agent_observations", ())
        .await
        .expect("drop agent_observations");

    for hook in ["SessionStart", "SubagentStart"] {
        assert_eq!(
            fixture
                .dispatch(&hook_payload("cx-e18", hook))
                .await
                .unwrap(),
            "",
            "{hook}"
        );
    }

    assert_eq!(
        fixture.events(),
        vec![
            OBSERVATION_WRITE_FAILED_EVENT,
            OBSERVATION_WRITE_FAILED_EVENT
        ]
    );
}
