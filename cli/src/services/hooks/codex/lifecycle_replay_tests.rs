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

const LIFECYCLE_TYPES: [&str; 7] = [
    "session_started",
    "session_ended",
    "subagent_started",
    "subagent_ended",
    "compaction_started",
    "compaction_ended",
    "permission_requested",
];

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

async fn replay(fixture: &Fixture, payloads: &[Value]) {
    for payload in payloads {
        let _ = fixture.dispatch(payload).await;
    }
}

fn lifecycle_rows(rows: Vec<ObservationRow>) -> Vec<ObservationRow> {
    rows.into_iter()
        .filter(|row| LIFECYCLE_TYPES.contains(&row.payload["type"].as_str().unwrap()))
        .collect()
}

fn summary(row: &ObservationRow) -> (String, Option<String>, String, Value) {
    (
        row.session_id.clone(),
        row.agent_id.clone(),
        row.harness.clone(),
        row.payload.clone(),
    )
}

fn root(session: &str, payload: Value) -> (String, Option<String>, String, Value) {
    (format!("cx_{session}"), None, "codex".to_owned(), payload)
}

fn child_turn() -> Value {
    json!({"harness": "codex", "thread_id": E18_CHILD_AGENT, "turn_id": E18_CHILD_TURN})
}

fn count_prefixed(ids: &[String], prefix: &str) -> usize {
    ids.iter().filter(|id| id.starts_with(prefix)).count()
}

#[tokio::test(flavor = "multi_thread")]
async fn cx_e18_stores_session_and_subagent_lifecycle_with_native_child_identity() {
    let fixture = Fixture::new().await;

    replay(&fixture, &hook_payloads("cx-e18")).await;
    let rows = lifecycle_rows(fixture.observations().await);

    assert_eq!(
        rows.iter().map(summary).collect::<Vec<_>>(),
        vec![
            root(
                E18_SESSION,
                json!({"type": "session_started", "source": "startup", "model_id": "gpt-6-luna"})
            ),
            (
                format!("cx_{E18_SESSION}"),
                Some(E18_CHILD_AGENT.to_owned()),
                "codex".to_owned(),
                json!({"type": "subagent_started", "agent_type": "default", "turn": child_turn()})
            ),
            (
                format!("cx_{E18_SESSION}"),
                Some(E18_CHILD_AGENT.to_owned()),
                "codex".to_owned(),
                json!({"type": "subagent_ended", "agent_type": "default", "turn": child_turn()})
            ),
            root(
                E18_SESSION,
                json!({"type": "session_ended", "reason": "other"})
            ),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cx_e18_replay_stores_each_subagent_fact_and_execution_observation_once() {
    let fixture = Fixture::new().await;
    let payloads = hook_payloads("cx-e18");

    replay(&fixture, &payloads).await;
    let first = fixture.observation_ids().await;
    replay(&fixture, &payloads).await;
    let second = fixture.observation_ids().await;

    assert_eq!(count_prefixed(&first, "life-"), 2);
    assert_eq!(count_prefixed(&second, "life-"), 2);
    assert!(count_prefixed(&first, "exec-") > 0);
    assert_eq!(
        count_prefixed(&second, "exec-"),
        count_prefixed(&first, "exec-")
    );
    let subagent_rows = |rows: &[ObservationRow]| {
        rows.iter()
            .filter(|row| {
                row.payload["type"] == "subagent_started" || row.payload["type"] == "subagent_ended"
            })
            .count()
    };
    assert_eq!(subagent_rows(&fixture.observations().await), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn cx_e18_replay_stores_each_subagent_response_message_and_part_once() {
    let fixture = Fixture::new().await;
    let payloads = hook_payloads("cx-e18");

    replay(&fixture, &payloads).await;
    let first = (
        fixture.subagent_message_count().await,
        fixture.subagent_parts().await.len(),
    );
    replay(&fixture, &payloads).await;
    let second = (
        fixture.subagent_message_count().await,
        fixture.subagent_parts().await.len(),
    );

    assert_eq!(first, (1, 1));
    assert_eq!(second, first);
}

#[tokio::test(flavor = "multi_thread")]
async fn cx_e18_subagent_stop_stores_one_text_response_with_native_agent_metadata() {
    let fixture = Fixture::new().await;

    replay(&fixture, &hook_payloads("cx-e18")).await;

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
}

#[tokio::test(flavor = "multi_thread")]
async fn subagent_stop_without_a_response_stores_the_observation_and_no_part() {
    let messages = [
        None,
        Some(Value::Null),
        Some(json!("")),
        Some(json!(" \n\t")),
    ];
    for message in messages {
        let fixture = Fixture::new().await;
        let mut payload = hook_payload("cx-e18", "SubagentStop");
        match &message {
            None => {
                payload
                    .as_object_mut()
                    .unwrap()
                    .remove("last_assistant_message");
            }
            Some(message) => payload["last_assistant_message"] = message.clone(),
        }

        assert_eq!(fixture.dispatch(&payload).await.unwrap(), "", "{message:?}");

        assert_eq!(
            fixture
                .observations()
                .await
                .iter()
                .map(summary)
                .collect::<Vec<_>>(),
            vec![(
                format!("cx_{E18_SESSION}"),
                Some(E18_CHILD_AGENT.to_owned()),
                "codex".to_owned(),
                json!({"type": "subagent_ended", "agent_type": "default", "turn": child_turn()})
            )],
            "{message:?}"
        );
        assert_eq!(fixture.subagent_message_count().await, 0, "{message:?}");
        assert!(fixture.subagent_parts().await.is_empty(), "{message:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn subagent_stop_without_a_turn_id_stores_the_observation_and_no_part() {
    for turn_id in [None, Some(""), Some("   ")] {
        let fixture = Fixture::new().await;
        let mut payload = hook_payload("cx-e18", "SubagentStop");
        match turn_id {
            None => {
                payload.as_object_mut().unwrap().remove("turn_id");
            }
            Some(turn_id) => payload["turn_id"] = json!(turn_id),
        }

        assert_eq!(fixture.dispatch(&payload).await.unwrap(), "", "{turn_id:?}");

        assert_eq!(
            fixture
                .observations()
                .await
                .into_iter()
                .map(|row| row.payload)
                .collect::<Vec<_>>(),
            vec![json!({"type": "subagent_ended", "agent_type": "default"})],
            "{turn_id:?}"
        );
        assert_eq!(fixture.subagent_message_count().await, 0, "{turn_id:?}");
        assert!(fixture.subagent_parts().await.is_empty(), "{turn_id:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn subagent_response_without_agent_type_stores_no_agent_type_metadata() {
    let fixture = Fixture::new().await;
    let mut payload = hook_payload("cx-e18", "SubagentStop");
    payload.as_object_mut().unwrap().remove("agent_type");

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
async fn cx_e20_stores_compaction_bounds_on_the_root_turn_and_the_compact_session_start() {
    let fixture = Fixture::new().await;

    replay(&fixture, &hook_payloads("cx-e20")).await;
    let rows = lifecycle_rows(fixture.observations().await);

    let turn =
        json!({"harness": "codex", "thread_id": E20_SESSION, "turn_id": E20_COMPACTION_TURN});
    assert_eq!(
        rows.iter().map(summary).collect::<Vec<_>>(),
        vec![
            root(
                E20_SESSION,
                json!({"type": "compaction_started", "trigger": "manual", "turn": turn})
            ),
            root(
                E20_SESSION,
                json!({"type": "compaction_ended", "trigger": "manual", "turn": turn})
            ),
            root(
                E20_SESSION,
                json!({"type": "session_started", "source": "compact", "model_id": "gpt-5.6-luna"})
            ),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cx_e23_stores_resume_and_fork_session_starts_in_their_own_sessions() {
    let fixture = Fixture::new().await;

    replay(&fixture, &hook_payloads("cx-e23")).await;
    let rows = lifecycle_rows(fixture.observations().await);

    assert_eq!(
        rows.iter().map(summary).collect::<Vec<_>>(),
        vec![
            root(
                E23_RESUMED_SESSION,
                json!({"type": "session_started", "source": "resume", "model_id": "gpt-6-luna"})
            ),
            root(
                E23_RESUMED_SESSION,
                json!({"type": "session_ended", "reason": "other"})
            ),
            root(
                E23_FORKED_SESSION,
                json!({"type": "session_started", "source": "fork", "model_id": "gpt-6-luna"})
            ),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cx_e28_permission_requests_store_native_permission_mode_without_tool_input() {
    let fixture = Fixture::new().await;

    for payload in hook_payloads("cx-e28") {
        let output = fixture.dispatch(&payload).await;
        if payload["hook_event_name"] == "PermissionRequest" {
            assert_eq!(output.unwrap(), "", "PermissionRequest must not decide");
        }
    }
    let rows = lifecycle_rows(fixture.observations().await);

    assert_eq!(
        rows.iter().map(summary).collect::<Vec<_>>(),
        vec![
            root(
                E28_SANDBOX_SESSION,
                json!({"type": "permission_requested", "tool_name": "Bash", "permission_mode": "default"})
            ),
            root(
                E28_MCP_SESSION,
                json!({"type": "permission_requested", "tool_name": "mcp__lab__lab_ok", "permission_mode": "bypassPermissions"})
            ),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn subagent_hook_without_valid_agent_id_fails_before_the_database_opens() {
    for hook in ["SubagentStart", "SubagentStop"] {
        for agent_id in [None, Some(""), Some("   ")] {
            let fixture = Fixture::new().await;
            let mut payload = hook_payload("cx-e18", hook);
            match agent_id {
                None => {
                    payload.as_object_mut().unwrap().remove("agent_id");
                }
                Some(agent_id) => payload["agent_id"] = json!(agent_id),
            }

            let error = fixture
                .dispatch_with_unavailable_db(&payload)
                .await
                .unwrap_err();

            assert_eq!(
                error.to_string(),
                format!(
                    "Invalid Codex {hook} payload: field 'agent_id' must be a non-empty string."
                ),
                "{hook} {agent_id:?}"
            );
            fixture.dispatch(&payload).await.unwrap_err();
            assert!(
                fixture.observations().await.is_empty(),
                "{hook} {agent_id:?}"
            );
            assert_eq!(
                fixture.subagent_message_count().await,
                0,
                "{hook} {agent_id:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_hook_without_session_or_tool_name_writes_nothing() {
    let cases = [
        ("cx-e18", "SessionStart", "session_id"),
        ("cx-e18", "SessionEnd", "session_id"),
        ("cx-e20", "PreCompact", "session_id"),
        ("cx-e28", "PermissionRequest", "tool_name"),
    ];
    for (experiment, hook, field) in cases {
        let fixture = Fixture::new().await;
        let mut payload = hook_payload(experiment, hook);
        payload.as_object_mut().unwrap().remove(field);

        let error = fixture.dispatch(&payload).await.unwrap_err();

        assert!(error.to_string().contains(field), "{hook}: {error}");
        assert!(fixture.observations().await.is_empty(), "{hook}");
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

    let rows = fixture.observations().await;
    assert_eq!(
        rows.iter().map(summary).collect::<Vec<_>>(),
        vec![(
            format!("cx_{E18_SESSION}"),
            Some(E18_CHILD_AGENT.to_owned()),
            "codex".to_owned(),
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
