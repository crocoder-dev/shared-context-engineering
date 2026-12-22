use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::tests::Fixture;
use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_db::{
    AgentObservation, InsertMessageInsert, InsertPartInsert, MessageRole, PartType,
};
use crate::services::agent_trace_export::AgentTraceExportReader;
use crate::services::hooks::claude_fixture::claude_fixture;
use crate::services::hooks::claude_observation::capture_claude_observation_at;
use crate::services::hooks::claude_transforms::{
    transform_claude_event, ClaudePatchEnrichment, ConversationEvent,
};
use crate::services::observability::traits::NoopLogger;

const CODEX_LIFECYCLE_HOOKS: [&str; 7] = [
    "SessionStart",
    "SessionEnd",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "PermissionRequest",
];
const CLAUDE_TOOL_EVENTS: [&str; 6] = [
    "PreToolUse-Read",
    "PostToolUse-Read",
    "PostToolBatch-parallel",
    "PostToolUseFailure-Read",
    "PreToolUse-Bash-subagent",
    "PostToolBatch-subagent",
];
const CLAUDE_TOOL_GENERATED_AT_MS: i64 = 1_797_344_390_000;
const CLAUDE_OBSERVED_AT_MS: i64 = 1_797_344_400_000;
const OBSERVED_AT_MS: i64 = 1_797_344_500_000;
const READ_TOOL_CALL: &str = "toolu_011ZgxmdfG2yfiMQKQKwGR5H";
const CLAUDE_SUBAGENT_TOOL_CALL: &str = "toolu_01TS6sVsdTARBNe6earDCCfN";
const CLAUDE_SUBAGENT: &str = "a9dfd61289de06ea9";
const CODEX_SUBAGENT: &str = "01a27106-de2b-75a3-8133-ca4b71cc8f9f";
const OPAQUE_SUBAGENT: &str = "opaque-agent-1";
const OPAQUE_SUBAGENT_RESPONSE: &str = "opaque-subagent-response-1";

fn contract_path(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/services/agent_trace_export/fixtures/shared_contract_v1")
        .join(file)
}

fn contract_rows(file: &str) -> Vec<Value> {
    let path = contract_path(file);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} should be readable: {error}", path.display()))
        .lines()
        .map(|line| serde_json::from_str(line).expect("contract fixture row"))
        .collect()
}

fn codex_lifecycle_payloads(experiment: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "src/services/hooks/fixtures/codex/{experiment}.jsonl"
    ));
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} should be readable: {error}", path.display()))
        .lines()
        .map(|line| {
            let mut line: Value = serde_json::from_str(line).expect("fixture line");
            line["payload"].take()
        })
        .filter(|payload| {
            CODEX_LIFECYCLE_HOOKS.contains(&payload["hook_event_name"].as_str().unwrap_or(""))
        })
        .collect()
}

fn observations_written_through_the_repository_db() -> Vec<AgentObservation> {
    let child = Some("01a27106-0000-7000-8000-000000000a9e");
    [
        ("claude", None, json!({"type": "model_changed", "from_model": "claude-sonnet-5-5", "to_model": "claude-opus-5-5", "source": "command"})),
        ("claude", None, json!({"type": "permission_denied", "tool_name": "Bash", "tool_call_id": "toolu_01PermissionDenied", "reason": "user rejected rm -rf /workspace/private", "permission_mode": "default"})),
        ("claude", None, json!({"type": "working_directory_changed", "old_cwd": "/workspace/repo", "new_cwd": "/workspace/repo/cli"})),
        ("codex", None, json!({"type": "session_started"})),
        ("codex", None, json!({"type": "session_ended"})),
        ("claude", None, json!({"type": "model_changed"})),
        ("codex", child, json!({"type": "subagent_started"})),
        ("codex", child, json!({"type": "subagent_ended"})),
        ("codex", None, json!({"type": "compaction_started"})),
        ("codex", None, json!({"type": "compaction_ended"})),
        ("codex", None, json!({"type": "permission_requested", "tool_name": "Bash"})),
        ("claude", None, json!({"type": "permission_denied", "tool_name": "Bash"})),
        ("claude", None, json!({"type": "working_directory_changed"})),
        ("opencode", None, json!({"type": "session_usage_reported", "tokens": {"input_tokens": 92, "output_tokens": 7, "cache_read_tokens": 384, "cache_write_tokens": 0, "reasoning_tokens": 0}})),
    ]
    .into_iter()
    .map(|(harness, agent_id, payload)| AgentObservation {
        session_id: match harness {
            "claude" => "cc_shared-contract".to_owned(),
            "opencode" => "oc_shared-contract".to_owned(),
            _ => "cx_shared-contract".to_owned(),
        },
        agent_id: agent_id.map(str::to_owned),
        harness,
        observed_at_ms: OBSERVED_AT_MS,
        payload: serde_json::from_value(payload).expect("shared lifecycle payload"),
    })
    .collect()
}

async fn persist_claude_conversation_event(
    db: &mut RepositoryAgentTraceDb,
    event: &Value,
    generated_at_unix_ms: i64,
) {
    let request = event.as_object().expect("Claude hook payload object");
    let events = transform_claude_event(
        request,
        ClaudePatchEnrichment::default(),
        generated_at_unix_ms,
    )
    .expect("Claude conversation event")
    .into_iter()
    .map(ConversationEvent::into_inserts)
    .collect();
    db.insert_conversation_events(events)
        .await
        .expect("Claude conversation event insert");
}

async fn insert_excluded_rows(db: &mut RepositoryAgentTraceDb) {
    db.execute(
        "INSERT INTO agent_observations (observation_id, session_id, harness, observed_at_ms, payload) VALUES ('local-historical', 'cc_shared-contract', 'claude', 1, ?1)",
        (json!({"type":"session_started","source":"startup"}).to_string(),),
    )
    .await
    .expect("local-only observation");
    for (message_id, part_type, text) in [
        (
            "cc:local:result:toolu_01Historical",
            PartType::ToolResult,
            r#"{"historical":"secret"}"#.to_owned(),
        ),
        (
            "cc:result:toolu_01ContentOmitted",
            PartType::ToolResult,
            json!({"tool_use_id":"toolu_01ContentOmitted","tool_name":"Bash","status":"success",
                   "input_truncated":false,"input_original_bytes":64,"truncated":false,
                   "original_bytes":5,"content_omitted":true})
            .to_string(),
        ),
    ] {
        db.insert_conversation_event(
            InsertMessageInsert {
                session_id: "cc_shared-contract".to_owned(),
                message_id: message_id.to_owned(),
                role: MessageRole::Assistant,
                generated_at_unix_ms: OBSERVED_AT_MS,
            },
            InsertPartInsert {
                part_type,
                text,
                session_id: "cc_shared-contract".to_owned(),
                message_id: message_id.to_owned(),
                generated_at_unix_ms: OBSERVED_AT_MS,
                tool_call_id: None,
                agent_id: None,
                agent_type: None,
            },
        )
        .await
        .expect("excluded conversation event");
    }
}

async fn seed(fixture: &Fixture) {
    for experiment in ["cx-e18", "cx-e20"] {
        for payload in codex_lifecycle_payloads(experiment) {
            fixture
                .dispatch(&payload)
                .await
                .expect("Codex lifecycle hook");
        }
    }
    let permission = codex_lifecycle_payloads("cx-e28")
        .into_iter()
        .next()
        .expect("CX-E28 PermissionRequest");
    fixture
        .dispatch(&permission)
        .await
        .expect("PermissionRequest");

    let mut db = fixture.db().await;
    for observation in observations_written_through_the_repository_db() {
        db.insert_agent_observation(observation)
            .await
            .expect("shared lifecycle observation");
    }
    for (offset, name) in (0..).zip(CLAUDE_TOOL_EVENTS) {
        persist_claude_conversation_event(
            &mut db,
            &claude_fixture(name),
            CLAUDE_TOOL_GENERATED_AT_MS + offset,
        )
        .await;
    }
    capture_claude_observation_at(
        &fixture.db_path(),
        &claude_fixture("SubagentStop"),
        CLAUDE_OBSERVED_AT_MS,
    )
    .await;
    insert_excluded_rows(&mut db).await;
    db.insert_conversation_event(
        InsertMessageInsert {
            session_id: "shared-contract".to_owned(),
            message_id: OPAQUE_SUBAGENT_RESPONSE.to_owned(),
            role: MessageRole::Assistant,
            generated_at_unix_ms: OBSERVED_AT_MS,
        },
        InsertPartInsert {
            part_type: PartType::Text,
            text: "Reviewed the change; no issues found.".to_owned(),
            session_id: "shared-contract".to_owned(),
            message_id: OPAQUE_SUBAGENT_RESPONSE.to_owned(),
            generated_at_unix_ms: OBSERVED_AT_MS,
            tool_call_id: None,
            agent_id: Some(OPAQUE_SUBAGENT.to_owned()),
            agent_type: Some("reviewer".to_owned()),
        },
    )
    .await
    .expect("opaque subagent response");
}

fn example_uuid_v7(id: &str, example_number: i64) -> String {
    let uuid = uuid::Uuid::parse_str(id).unwrap_or_else(|_| panic!("{id} is a UUID"));
    assert_eq!(uuid.get_version_num(), 7, "{id}");
    format!("01a27100-0000-7000-8000-{example_number:012}")
}

fn with_example_observation_ids(rows: Vec<Value>) -> Vec<Value> {
    rows.into_iter()
        .map(|mut row| {
            let id = row["observationId"].as_str().expect("observationId");
            if !id.starts_with("life-") {
                let source_row_id = row["sourceRowId"].as_i64().expect("sourceRowId");
                row["observationId"] = example_uuid_v7(id, source_row_id).into();
            }
            row
        })
        .collect()
}

fn with_example_claude_completion_ids(rows: Vec<Value>) -> Vec<Value> {
    rows.into_iter()
        .map(|mut row| {
            let message_id = row["messageId"].as_str().expect("messageId");
            if let Some(rest) = message_id.strip_prefix("cc:subagent:") {
                let (agent_id, completion_id) =
                    rest.split_once(':').expect("cc:subagent:<agent>:<id>");
                row["messageId"] = format!(
                    "cc:subagent:{agent_id}:{}",
                    example_uuid_v7(completion_id, 0)
                )
                .into();
            }
            row
        })
        .collect()
}

fn json_rows<T: serde::Serialize>(rows: Vec<T>) -> Vec<Value> {
    rows.into_iter()
        .map(|row| serde_json::to_value(row).expect("row JSON"))
        .collect()
}

async fn exported(db: &RepositoryAgentTraceDb) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let reader = AgentTraceExportReader::new(db, &NoopLogger);
    let observations = json_rows(
        reader
            .read_agent_observations_after(0, 100)
            .await
            .expect("observations"),
    );
    let messages = json_rows(reader.read_messages_after(0, 100).await.expect("messages"));
    let parts = json_rows(reader.read_parts_after(0, 100).await.expect("parts"));
    (
        with_example_observation_ids(observations),
        with_example_claude_completion_ids(messages),
        with_example_claude_completion_ids(parts),
    )
}

#[tokio::test]
async fn reader_output_equals_the_fixtures_and_withholds_private_rows() {
    let fixture = Fixture::new().await;
    seed(&fixture).await;

    let (observations, messages, parts) = exported(&fixture.db().await).await;

    assert_eq!(observations, contract_rows("observations.jsonl"));
    assert_eq!(messages, contract_rows("messages.jsonl"));
    assert_eq!(parts, contract_rows("parts.jsonl"));
    assert!(observations
        .iter()
        .all(|row| !row["observationId"].as_str().unwrap().starts_with("local-")));
    for row in messages.iter().chain(&parts) {
        let message_id = row["messageId"].as_str().unwrap();
        assert!(!message_id.starts_with("cc:local:"), "{message_id}");
    }
    assert!(parts
        .iter()
        .all(|row| row["messageId"] != "cc:result:toolu_01ContentOmitted"));
    let exported = json!([observations, messages, parts]).to_string();
    for private in ["user rejected", "content_omitted", "historical"] {
        assert!(!exported.contains(private), "{private}");
    }
}

#[test]
fn fixtures_cover_every_shared_type_tool_call_correlation_and_agent_metadata() {
    let types: Vec<String> = contract_rows("observations.jsonl")
        .iter()
        .map(|row| {
            let payload: Value = serde_json::from_str(row["payload"].as_str().unwrap()).unwrap();
            payload["type"].as_str().unwrap().to_owned()
        })
        .collect();
    for expected in [
        "session_started",
        "session_ended",
        "model_changed",
        "subagent_started",
        "subagent_ended",
        "compaction_started",
        "compaction_ended",
        "permission_requested",
        "permission_denied",
        "working_directory_changed",
    ] {
        assert!(
            types.iter().filter(|kind| *kind == expected).count() >= 2,
            "{expected} needs a populated and an all-optional-absent row"
        );
    }
    assert_eq!(
        types
            .iter()
            .filter(|kind| *kind == "session_usage_reported")
            .count(),
        1
    );
    assert!(types.iter().any(|kind| kind.starts_with("claude_")));

    let parts = contract_rows("parts.jsonl");
    let metadata = |message_id: &str| {
        let row = parts
            .iter()
            .find(|row| row["messageId"] == message_id)
            .unwrap_or_else(|| panic!("{message_id}"));
        ["toolCallId", "agentId", "agentType"].map(|key| row.get(key).cloned())
    };
    let some = |value: &str| Some(json!(value));
    for stage in ["attempt", "result", "batch"] {
        assert_eq!(
            metadata(&format!("cc:{stage}:{READ_TOOL_CALL}")),
            [some(READ_TOOL_CALL), None, None]
        );
    }
    for stage in ["attempt", "batch"] {
        assert_eq!(
            metadata(&format!("cc:{stage}:{CLAUDE_SUBAGENT_TOOL_CALL}")),
            [
                some(CLAUDE_SUBAGENT_TOOL_CALL),
                some(CLAUDE_SUBAGENT),
                some("general-purpose")
            ]
        );
    }
    assert_eq!(
        metadata(&format!(
            "cx:subagent:{CODEX_SUBAGENT}:01a27106-de3f-7683-9eb6-5d9ea17c5118"
        )),
        [None, some(CODEX_SUBAGENT), some("default")]
    );
    assert_eq!(
        metadata(&format!(
            "cc:subagent:{CLAUDE_SUBAGENT}:01a27100-0000-7000-8000-000000000000"
        )),
        [None, some(CLAUDE_SUBAGENT), some("general-purpose")]
    );
    assert_eq!(
        metadata(OPAQUE_SUBAGENT_RESPONSE),
        [None, some(OPAQUE_SUBAGENT), some("reviewer")]
    );
}
