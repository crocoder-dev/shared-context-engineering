use std::collections::BTreeSet;

use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::{
    check_message_row, check_observation_identity, check_observation_payload,
    check_observation_row, check_part, check_part_row, contract, encoded_bytes, DataClass,
    FieldRule, Kind, Violation, ViolationKind,
};

const PARTS_FIXTURE: &str = include_str!("../fixtures/control_plane/sce_conversation_parts.jsonl");
const MESSAGES_FIXTURE: &str =
    include_str!("../fixtures/control_plane/sce_conversation_messages.jsonl");
const OBSERVATIONS_EXTENDED_FIXTURE: &str =
    include_str!("../fixtures/control_plane/agent_observations_extended.jsonl");
const OBSERVATIONS_NEW_TYPES_FIXTURE: &str =
    include_str!("../fixtures/control_plane/agent_observations_new_types.jsonl");

const ID_BOUND: usize = 3_074;
const LONG_BOUND: usize = 16_384;
const NESTED_BOUND: usize = 16_384;
const TOOL_PART_BOUND: usize = 40_960;
const PROMPT_EXPANSION_BOUND: usize = 24_576;
const UUIDV7: &str = "0198c0de-0000-7000-8000-000000000001";

fn jsonl(source: &str) -> Vec<Value> {
    source
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("fixture line should be JSON"))
        .collect()
}

fn outbound_part_row(fixture: &Value) -> Value {
    json!({
        "sourceRowId": fixture["source_row_id"],
        "sessionId": fixture["session_id"],
        "messageId": fixture["message_id"],
        "type": fixture["part_type"],
        "text": fixture["text"],
        "generatedAtUnixMs": fixture["generated_at_unix_ms"],
    })
}

fn outbound_message_row(fixture: &Value) -> Value {
    json!({
        "sourceRowId": fixture["source_row_id"],
        "sessionId": fixture["session_id"],
        "messageId": fixture["message_id"],
        "role": fixture["role"],
        "generatedAtUnixMs": fixture["generated_at_unix_ms"],
    })
}

fn observation_fixtures() -> Vec<(Map<String, Value>, Map<String, Value>)> {
    jsonl(OBSERVATIONS_EXTENDED_FIXTURE)
        .into_iter()
        .chain(jsonl(OBSERVATIONS_NEW_TYPES_FIXTURE))
        .map(|fixture| {
            (
                fixture["metadata_only"]
                    .as_object()
                    .expect("metadata")
                    .clone(),
                fixture["content"].as_object().expect("content").clone(),
            )
        })
        .collect()
}

fn merged_payload(metadata: &Map<String, Value>, content: &Map<String, Value>) -> Value {
    let mut payload = metadata.clone();
    payload.extend(content.clone());
    Value::Object(payload)
}

fn observation_row(payload: &Value, agent_id: Option<&str>) -> Value {
    json!({
        "sourceRowId": 7,
        "observationId": Uuid::now_v7().to_string(),
        "sessionId": "cc_session-a",
        "agentId": agent_id,
        "harness": "claude",
        "observedAtMs": 1_786_780_800_000_i64,
        "payload": serde_json::to_string(payload).expect("payload"),
    })
}

fn observation_rules(
    observation_type: &str,
) -> (&'static std::collections::BTreeMap<String, FieldRule>, bool) {
    let observations = &contract().observations;
    observations
        .existing_types
        .get(observation_type)
        .map(|rules| (rules, false))
        .or_else(|| {
            observations
                .new_types
                .get(observation_type)
                .map(|rules| (rules, true))
        })
        .unwrap_or_else(|| panic!("unknown observation type {observation_type}"))
}

fn violation(path: &str, kind: ViolationKind) -> Violation {
    Violation {
        path: path.to_owned(),
        kind,
    }
}

fn over_bytes(path: &str, bytes: usize, max: usize) -> Violation {
    violation(path, ViolationKind::OverBytes { bytes, max })
}

fn tool_result_text(extra: &Value) -> String {
    let mut part = json!({
        "tool_use_id": "toolu_01",
        "tool_name": "Bash",
        "status": "success",
        "input": {"command": "ls"},
        "response": {"stdout": "README.md"},
        "input_truncated": false,
        "input_original_bytes": 17,
        "truncated": false,
        "original_bytes": 23,
    });
    merge(&mut part, extra);
    part.to_string()
}

fn merge(target: &mut Value, extra: &Value) {
    let target = target.as_object_mut().expect("object");
    for (key, value) in extra.as_object().expect("object") {
        target.insert(key.clone(), value.clone());
    }
}

fn check_tool_result(extra: &Value) -> Vec<Violation> {
    check_part(
        "tool_result",
        "cc:result:toolu_01",
        &tool_result_text(extra),
    )
}

fn check_payload(payload: &Value) -> Vec<Violation> {
    check_observation_payload(payload)
}

fn encoded_multibyte_string(bytes: usize) -> String {
    let body = bytes - 2;
    let mut text = "é".repeat(body / 2);
    if body % 2 == 1 {
        text.push('a');
    }
    assert_eq!(encoded_bytes(&Value::String(text.clone())), bytes);
    text
}

#[test]
fn contract_records_its_control_plane_source() {
    let contract = contract();
    assert_eq!(contract.source.repository, "crocoder-dev/control-plane");
    assert_eq!(contract.source.pull_request, 224);
    assert!(contract.source.commit.starts_with("56b057f"));
    assert_eq!(contract.source.documents.len(), 4);
}

#[test]
fn contract_rules_are_complete_and_resolvable() {
    fn assert_rule(rule: &FieldRule, path: &str, top_level: bool) {
        let contract = contract();
        let shape = rule.reference.as_ref().map_or(rule, |reference| {
            contract
                .value_types
                .get(reference)
                .unwrap_or_else(|| panic!("{path}: unknown ref {reference}"))
        });
        let kind = shape.kind.unwrap_or_else(|| panic!("{path}: no kind"));
        if top_level {
            assert!(rule.class.is_some(), "{path}: no data class");
        }
        if let Some(membership) = &rule.membership {
            assert!(
                contract.enums.contains_key(membership),
                "{path}: unknown enum"
            );
        }
        match kind {
            Kind::String => assert!(rule.bound.is_some(), "{path}: string without bound"),
            Kind::Enum => assert!(shape
                .values
                .as_ref()
                .is_some_and(|values| !values.is_empty())),
            Kind::Object => {
                for (name, field) in shape.fields.as_ref().expect("fields") {
                    assert_rule(field, &format!("{path}.{name}"), false);
                }
            }
            Kind::Array => {
                assert_rule(
                    shape.element.as_deref().expect("element"),
                    &format!("{path}[]"),
                    false,
                );
            }
            Kind::Integer | Kind::Number | Kind::Boolean | Kind::Json => {}
        }
    }

    let contract = contract();
    for (part_name, part) in [
        ("tool", &contract.parts.tool),
        ("prompt_expansion", &contract.parts.prompt_expansion),
    ] {
        for (name, rule) in &part.fields {
            assert_rule(rule, &format!("{part_name}.{name}"), true);
        }
    }
    for types in [
        &contract.observations.existing_types,
        &contract.observations.new_types,
    ] {
        for (observation_type, rules) in types {
            for (name, rule) in rules {
                assert_rule(rule, &format!("{observation_type}.{name}"), true);
            }
        }
    }
    assert_eq!(contract.observations.new_types.len(), 9);
    assert_eq!(contract.parts.subagent_response.class, DataClass::S);
}

#[test]
fn accepts_every_vendored_part_and_message_row() {
    let parts = jsonl(PARTS_FIXTURE);
    let messages = jsonl(MESSAGES_FIXTURE);
    assert_eq!(parts.len(), 13);
    assert_eq!(parts.len(), messages.len());

    for (part, message) in parts.iter().zip(&messages) {
        let part_row = outbound_part_row(part);
        assert_eq!(check_part_row(&part_row), vec![], "part {part}");
        assert_eq!(
            check_message_row(&outbound_message_row(message), &part_row),
            vec![],
            "message {message}"
        );
    }
}

#[test]
fn vendored_parts_exercise_every_structured_part_field() {
    let contract = contract();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for part in jsonl(PARTS_FIXTURE) {
        let part_type = part["part_type"].as_str().expect("part_type");
        let Ok(Value::Object(text)) =
            serde_json::from_str::<Value>(part["text"].as_str().expect("text"))
        else {
            continue;
        };
        let shape = if part_type == "prompt_expansion" {
            "prompt_expansion"
        } else {
            "tool"
        };
        seen.extend(text.keys().map(|key| (shape.to_owned(), key.clone())));
    }
    for (shape, part) in [
        ("tool", &contract.parts.tool),
        ("prompt_expansion", &contract.parts.prompt_expansion),
    ] {
        for name in part.fields.keys() {
            assert!(
                seen.contains(&(shape.to_owned(), name.clone())),
                "no vendored fixture carries {shape}.{name}"
            );
        }
    }
}

#[test]
fn accepts_every_vendored_observation_with_matching_data_classes() {
    let fixtures = observation_fixtures();
    assert_eq!(fixtures.len(), 18);
    for (metadata, content) in &fixtures {
        let payload = merged_payload(metadata, content);
        let observation_type = payload["type"].as_str().expect("type");
        let agent_id = contract()
            .observations
            .subagent_types_require_agent_id
            .iter()
            .any(|required| required == observation_type)
            .then_some("agent-7");
        assert_eq!(check_payload(&payload), vec![], "payload {payload}");
        assert_eq!(
            check_observation_row(&observation_row(&payload, agent_id)),
            vec![]
        );

        let (rules, _) = observation_rules(observation_type);
        for name in metadata.keys().filter(|name| *name != "type") {
            assert_eq!(
                rules[name].class,
                Some(DataClass::M),
                "{observation_type}.{name}"
            );
        }
        for name in content.keys() {
            assert!(
                matches!(rules[name].class, Some(DataClass::S | DataClass::MAndS)),
                "{observation_type}.{name} is content in the Control Plane fixture"
            );
        }
    }
}

#[test]
fn vendored_observations_exercise_every_new_field_and_hook_type() {
    let fixtures = observation_fixtures();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for (metadata, content) in &fixtures {
        let observation_type = metadata["type"].as_str().expect("type").to_owned();
        seen.insert((observation_type.clone(), "type".to_owned()));
        for name in metadata.keys().chain(content.keys()) {
            seen.insert((observation_type.clone(), name.clone()));
        }
    }
    let observations = &contract().observations;
    for (observation_type, rules) in &observations.existing_types {
        if matches!(
            observation_type.as_str(),
            "claude_model_usage" | "claude_model_invocation_time"
        ) {
            continue;
        }
        assert!(seen.contains(&(observation_type.clone(), "type".to_owned())));
        for name in rules
            .iter()
            .filter(|(_, rule)| rule.new)
            .map(|(name, _)| name)
        {
            assert!(
                seen.contains(&(observation_type.clone(), name.clone())),
                "no vendored fixture carries {observation_type}.{name}"
            );
        }
    }
    for (observation_type, rules) in &observations.new_types {
        for name in rules.keys() {
            assert!(
                seen.contains(&(observation_type.clone(), name.clone())),
                "no vendored fixture carries {observation_type}.{name}"
            );
        }
    }
}

#[test]
fn rejects_unlisted_fields_at_every_level() {
    assert_eq!(
        check_tool_result(&json!({"scratchpad_dir": "/tmp/x"})),
        vec![violation(
            "text.scratchpad_dir",
            ViolationKind::UnlistedField
        )]
    );
    assert_eq!(
        check_tool_result(
            &json!({"mcp_server": {"name": "docs", "source": "user", "url": "https://x"}})
        ),
        vec![violation(
            "text.mcp_server.url",
            ViolationKind::UnlistedField
        )]
    );
    assert_eq!(
        check_payload(&json!({"type": "claude_setup", "trigger": "init", "cwd": "/work"})),
        vec![violation("payload.cwd", ViolationKind::UnlistedField)]
    );
    assert_eq!(
        check_payload(&json!({
            "type": "claude_permission_request",
            "tool_name": "Bash",
            "permission_suggestions": [{"type": "addRules", "rules": [{"toolName": "Bash", "extra": 1}]}],
        })),
        vec![violation(
            "payload.permission_suggestions[0].rules[0].extra",
            ViolationKind::UnlistedField
        )]
    );
    assert_eq!(
        check_payload(&json!({
            "type": "claude_stop",
            "background_tasks": [{"id": "bg-1", "output": "secret"}],
        })),
        vec![violation(
            "payload.background_tasks[0].output",
            ViolationKind::UnlistedField
        )]
    );
}

#[test]
fn rejects_wrong_value_kinds() {
    assert_eq!(
        check_tool_result(&json!({"duration_ms": "12"})),
        vec![violation(
            "text.duration_ms",
            ViolationKind::WrongKind(Kind::Integer)
        )]
    );
    assert_eq!(
        check_tool_result(&json!({"duration_ms": -1})),
        vec![violation(
            "text.duration_ms",
            ViolationKind::WrongKind(Kind::Integer)
        )]
    );
    assert_eq!(
        check_tool_result(&json!({"duration_ms": 9_007_199_254_740_991_u64})),
        vec![]
    );
    assert_eq!(
        check_tool_result(&json!({"duration_ms": 9_007_199_254_740_992_u64})),
        vec![violation(
            "text.duration_ms",
            ViolationKind::WrongKind(Kind::Integer)
        )]
    );
    assert_eq!(
        check_tool_result(&json!({"agent_id": null})),
        vec![violation(
            "text.agent_id",
            ViolationKind::WrongKind(Kind::String)
        )]
    );
    assert_eq!(
        check_tool_result(&json!({"agent_id": ""})),
        vec![violation(
            "text.agent_id",
            ViolationKind::WrongKind(Kind::String)
        )]
    );
    assert_eq!(
        check_payload(
            &json!({"type": "claude_session_start", "source": "startup", "context_tokens": 1.5})
        ),
        vec![violation(
            "payload.context_tokens",
            ViolationKind::WrongKind(Kind::Integer)
        )]
    );
    assert_eq!(
        check_payload(
            &json!({"type": "claude_session_start", "source": "startup", "estimated_cache_write_usd": 0.5})
        ),
        vec![]
    );
    assert_eq!(
        check_payload(
            &json!({"type": "claude_session_start", "source": "startup", "estimated_cache_write_usd": -0.5})
        ),
        vec![violation(
            "payload.estimated_cache_write_usd",
            ViolationKind::WrongKind(Kind::Number)
        )]
    );
    assert_eq!(
        check_payload(&json!({"type": "claude_stop", "stop_hook_active": "false"})),
        vec![violation(
            "payload.stop_hook_active",
            ViolationKind::WrongKind(Kind::Boolean)
        )]
    );
    assert_eq!(
        check_payload(&json!({"type": "claude_session_start", "source": "boot"})),
        vec![violation(
            "payload.source",
            ViolationKind::NotInEnum("boot".to_owned())
        )]
    );
}

#[test]
fn permission_mode_membership_is_left_to_the_transformer() {
    assert_eq!(
        check_payload(
            &json!({"type": "claude_user_prompt_submit", "permission_mode": "futureMode"})
        ),
        vec![]
    );
}

#[test]
fn null_optional_observation_field_is_absent_but_null_required_field_is_missing() {
    assert_eq!(
        check_payload(&json!({"type": "claude_setup", "trigger": "init", "prompt_id": null})),
        vec![]
    );
    assert_eq!(
        check_payload(&json!({"type": "claude_config_change", "source": null})),
        vec![violation("payload.source", ViolationKind::MissingField)]
    );
    assert_eq!(
        check_payload(&json!({"type": "claude_setup"})),
        vec![violation("payload.trigger", ViolationKind::MissingField)]
    );
}

#[test]
fn enforces_tool_part_status_rules() {
    assert_eq!(
        check_tool_result(&json!({"permission_mode": "default"})),
        vec![violation(
            "text.permission_mode",
            ViolationKind::NotAllowedForStatus("success".to_owned())
        )]
    );
    assert_eq!(
        check_part(
            "tool_call",
            "cc:attempt:toolu_01",
            &tool_result_text(&json!({"status": "success"}))
        ),
        vec![
            violation(
                "text.status",
                ViolationKind::UnknownStatus("success".to_owned())
            ),
            violation("messageId", ViolationKind::UnmatchedIdentity),
        ]
    );
    assert_eq!(
        check_part(
            "tool_failure",
            "cc:tool:toolu_01",
            &tool_result_text(&json!({"status": "error", "error": "", "is_interrupt": false}))
        ),
        vec![
            violation("text.is_interrupt", ViolationKind::MustBeTrue),
            violation(
                "text.response",
                ViolationKind::NotAllowedForStatus("error".to_owned())
            ),
        ]
    );
    let mut missing = serde_json::from_str::<Value>(&tool_result_text(&json!({}))).expect("json");
    missing.as_object_mut().expect("object").remove("truncated");
    assert_eq!(
        check_part("tool_result", "cc:result:toolu_01", &missing.to_string()),
        vec![violation("text.truncated", ViolationKind::MissingField)]
    );
}

#[test]
fn id_bound_counts_json_escapes() {
    let at_bound = "\"".repeat((ID_BOUND - 2) / 2);
    assert_eq!(check_tool_result(&json!({"agent_type": at_bound})), vec![]);
    let over_bound = format!("{at_bound}a");
    assert_eq!(
        check_tool_result(&json!({"agent_type": over_bound})),
        vec![over_bytes("text.agent_type", ID_BOUND + 1, ID_BOUND)]
    );
}

#[test]
fn long_bound_counts_utf8_bytes_of_multibyte_characters() {
    let at_bound = encoded_multibyte_string(LONG_BOUND);
    assert_eq!(check_tool_result(&json!({"input": at_bound})), vec![]);
    assert_eq!(
        check_tool_result(&json!({"input": format!("{at_bound}a")})),
        vec![over_bytes("text.input", LONG_BOUND + 1, LONG_BOUND)]
    );
    assert_eq!(
        check_payload(&json!({"type": "claude_cwd_changed", "new_cwd": format!("{at_bound}a")})),
        vec![over_bytes("payload.new_cwd", LONG_BOUND + 1, LONG_BOUND)]
    );
}

#[test]
fn existing_observation_strings_keep_the_utf16_code_unit_rule() {
    let at_bound = "😀".repeat(256);
    assert_eq!(
        check_payload(
            &json!({"type": "claude_session_start", "source": "startup", "model_id": at_bound})
        ),
        vec![]
    );
    assert_eq!(
        check_payload(
            &json!({"type": "claude_session_start", "source": "startup", "model_id": format!("{at_bound}a")})
        ),
        vec![violation(
            "payload.model_id",
            ViolationKind::OverUtf16Units {
                units: 513,
                max: 512
            }
        )]
    );
}

#[test]
fn tool_part_text_bound_is_exact() {
    let base = json!({
        "input": encoded_multibyte_string(LONG_BOUND),
        "response": encoded_multibyte_string(LONG_BOUND),
        "agent_type": "t".repeat(ID_BOUND - 2),
        "effort_level": "e".repeat(ID_BOUND - 2),
        "agent_id": "",
    });
    let unpadded = tool_result_text(&base).len();
    let padding = TOOL_PART_BOUND - unpadded;
    assert!(
        padding < ID_BOUND - 2,
        "padding {padding} must fit in agent_id"
    );

    let mut at_bound = base.clone();
    merge(&mut at_bound, &json!({"agent_id": "a".repeat(padding)}));
    assert_eq!(tool_result_text(&at_bound).len(), TOOL_PART_BOUND);
    assert_eq!(check_tool_result(&at_bound), vec![]);

    let mut over_bound = base;
    merge(
        &mut over_bound,
        &json!({"agent_id": "a".repeat(padding + 1)}),
    );
    assert_eq!(
        check_tool_result(&over_bound),
        vec![over_bytes("text", TOOL_PART_BOUND + 1, TOOL_PART_BOUND)]
    );
}

#[test]
fn prompt_expansion_text_bound_is_exact() {
    let text = |args_len: usize| {
        json!({
            "expansion_type": "slash_command",
            "command_name": "sce-plan",
            "command_args": "a".repeat(args_len),
            "prompt": encoded_multibyte_string(LONG_BOUND),
        })
        .to_string()
    };
    let message_id = format!("cc:expansion:{UUIDV7}");
    let args_len = PROMPT_EXPANSION_BOUND - text(0).len();
    assert_eq!(text(args_len).len(), PROMPT_EXPANSION_BOUND);
    assert_eq!(
        check_part("prompt_expansion", &message_id, &text(args_len)),
        vec![]
    );
    assert_eq!(
        check_part("prompt_expansion", &message_id, &text(args_len + 1)),
        vec![over_bytes(
            "text",
            PROMPT_EXPANSION_BOUND + 1,
            PROMPT_EXPANSION_BOUND
        )]
    );
    assert_eq!(
        check_part(
            "prompt_expansion",
            &message_id,
            &json!({"prompt": "x"}).to_string()
        ),
        vec![violation("text.command_name", ViolationKind::MissingField)]
    );
}

#[test]
fn subagent_response_bound_counts_the_json_encoded_string() {
    let message_id = format!("cc:subagent:agent-7:{UUIDV7}");
    let at_bound = "\n".repeat((LONG_BOUND - 2) / 2);
    assert_eq!(check_part("text", &message_id, &at_bound), vec![]);
    assert_eq!(
        check_part("text", &message_id, &format!("{at_bound}a")),
        vec![over_bytes("text", LONG_BOUND + 1, LONG_BOUND)]
    );
    let over_bound_plain_text = "a".repeat(LONG_BOUND * 2);
    assert_eq!(check_part("text", UUIDV7, &over_bound_plain_text), vec![]);
}

#[test]
fn nested_values_enforce_element_and_byte_bounds() {
    let tasks = |count: usize| json!({"type": "claude_stop", "background_tasks": vec![json!({"id": "bg"}); count]});
    assert_eq!(check_payload(&tasks(64)), vec![]);
    assert_eq!(
        check_payload(&tasks(65)),
        vec![violation(
            "payload.background_tasks",
            ViolationKind::OverElements { count: 65, max: 64 }
        )]
    );

    let description = "d".repeat(LONG_BOUND / 2);
    let payload = json!({
        "type": "claude_stop",
        "background_tasks": [{"description": description}, {"description": description}],
    });
    let bytes = encoded_bytes(&payload["background_tasks"]);
    assert!(bytes > NESTED_BOUND);
    assert_eq!(
        check_payload(&payload),
        vec![over_bytes("payload.background_tasks", bytes, NESTED_BOUND)]
    );
}

#[test]
fn payload_bound_applies_only_while_new_content_can_be_dropped() {
    let iterations: Vec<Value> = (0..2_000)
        .map(|_| json!({"input_tokens": 1_000_000, "output_tokens": 1_000_000}))
        .collect();
    let usage =
        json!({"type": "claude_model_usage", "message_id": "msg_01", "iterations": iterations});
    assert!(encoded_bytes(&usage) > 65_536);
    assert_eq!(check_payload(&usage), vec![]);

    let oversized = json!({
        "type": "claude_subagent_stop",
        "agent_transcript_path": "p".repeat(70_000),
    });
    let violations = check_payload(&oversized);
    assert_eq!(
        violations,
        vec![
            over_bytes("payload.agent_transcript_path", 70_002, LONG_BOUND),
            over_bytes("payload", encoded_bytes(&oversized), 65_536),
        ]
    );
}

#[test]
fn rejects_local_only_and_mismatched_part_identities() {
    let text = tool_result_text(&json!({}));
    assert_eq!(
        check_part("tool_result", "cc:result:toolu_01", &text),
        vec![]
    );
    assert_eq!(
        check_part("tool_result", "cc:local:result:toolu_01", &text),
        vec![violation("messageId", ViolationKind::LocalOnlyIdentity)]
    );
    assert_eq!(
        check_part("tool_result", "cc:result:toolu_02", &text),
        vec![violation("messageId", ViolationKind::UnmatchedIdentity)]
    );
    assert_eq!(
        check_part("tool_result", "cc:batch:toolu_01", &text),
        vec![violation("messageId", ViolationKind::UnmatchedIdentity)]
    );
    let expansion = json!({"command_name": "sce-plan"}).to_string();
    assert_eq!(
        check_part(
            "prompt_expansion",
            &format!("cc:expansion:{}", Uuid::new_v4()),
            &expansion
        ),
        vec![violation("messageId", ViolationKind::UnmatchedIdentity)]
    );
    assert_eq!(
        check_part("text", &format!("cc:subagent::{UUIDV7}"), "reply"),
        vec![violation("messageId", ViolationKind::UnmatchedIdentity)]
    );
    assert_eq!(
        check_part(
            "text",
            &format!("cc:subagent:agent:with:colons:{UUIDV7}"),
            "reply"
        ),
        vec![]
    );
    assert_eq!(
        check_part("diff", UUIDV7, "x"),
        vec![violation(
            "type",
            ViolationKind::UnknownPartType("diff".to_owned())
        )]
    );
}

#[test]
fn rejects_local_only_and_mismatched_observation_identities() {
    let uuid = Uuid::now_v7().to_string();
    let sha = "ab".repeat(32);
    assert_eq!(check_observation_identity("claude_stop", &uuid), vec![]);
    assert_eq!(
        check_observation_identity("claude_stop", &format!("local-{uuid}")),
        vec![violation("observationId", ViolationKind::LocalOnlyIdentity)]
    );
    assert_eq!(
        check_observation_identity("claude_stop", &Uuid::new_v4().to_string()),
        vec![violation("observationId", ViolationKind::UnmatchedIdentity)]
    );
    assert_eq!(
        check_observation_identity("claude_model_usage", &format!("claude-usage-{sha}")),
        vec![]
    );
    assert_eq!(
        check_observation_identity(
            "claude_model_usage",
            &format!("claude-usage-{}", sha.to_uppercase())
        ),
        vec![violation("observationId", ViolationKind::UnmatchedIdentity)]
    );
    assert_eq!(
        check_observation_identity("claude_stop", &format!("claude-usage-{sha}")),
        vec![violation("observationId", ViolationKind::UnmatchedIdentity)]
    );
}

#[test]
fn rejects_malformed_rows() {
    let part_row = outbound_part_row(&jsonl(PARTS_FIXTURE)[1]);
    let mut extra_key = part_row.clone();
    merge(&mut extra_key, &json!({"partType": "tool_call"}));
    assert_eq!(
        check_part_row(&extra_key),
        vec![violation(
            "row",
            ViolationKind::RowKeys {
                missing: vec![],
                unlisted: vec!["partType".to_owned()]
            }
        )]
    );

    let message = outbound_message_row(&jsonl(MESSAGES_FIXTURE)[1]);
    let mut user_role = message.clone();
    merge(&mut user_role, &json!({"role": "user"}));
    assert_eq!(
        check_message_row(&user_role, &part_row),
        vec![violation(
            "role",
            ViolationKind::RoleNotAllowed("user".to_owned())
        )]
    );
    let mut other_time = message;
    merge(&mut other_time, &json!({"generatedAtUnixMs": 1}));
    assert_eq!(
        check_message_row(&other_time, &part_row),
        vec![violation(
            "generatedAtUnixMs",
            ViolationKind::MismatchedPairing
        )]
    );

    let subagent_stop = json!({"type": "claude_subagent_stop", "agent_type": "Plan"});
    assert_eq!(
        check_observation_row(&observation_row(&subagent_stop, None)),
        vec![violation("agentId", ViolationKind::MissingAgentId)]
    );
    let mut wrong_harness =
        observation_row(&json!({"type": "claude_setup", "trigger": "init"}), None);
    merge(&mut wrong_harness, &json!({"harness": "opencode"}));
    assert_eq!(
        check_observation_row(&wrong_harness),
        vec![violation("harness", ViolationKind::UnexpectedValue)]
    );
}

const PAYLOAD_BOUND: usize = 65_536;

fn tool_input_text_overhead(tool_input: &Value) -> usize {
    let submitted = tool_input.to_string();
    assert!(!submitted.bytes().any(|byte| byte < 0x20));
    2 + submitted
        .bytes()
        .filter(|byte| matches!(byte, b'"' | b'\\'))
        .count()
}

fn large_permission_request(tool_input: &Value, prompt_id: &str) -> Value {
    let control = "\u{1}".repeat(512);
    json!({
        "type": "claude_permission_request",
        "tool_name": control,
        "permission_mode": control,
        "tool_input": tool_input,
        "permission_suggestions": [{"directories": ["d".repeat(16_300)]}],
        "mcp_server": {"name": "n".repeat(3_072), "source": "s".repeat(3_072)},
        "effort_level": "e".repeat(3_072),
        "prompt_id": prompt_id,
    })
}

#[test]
fn payload_bound_measures_tool_input_as_stored_json_text() {
    let tool_input = json!({
        "command": "\"".repeat(7_300),
        "env": {"PATH": "\\".repeat(500), "LANG": "é".repeat(200)},
        "args": [1, true, {"nested": ["x", "€"]}],
    });
    let submitted_tool_input = encoded_bytes(&tool_input);
    assert!(submitted_tool_input <= LONG_BOUND);
    let overhead = tool_input_text_overhead(&tool_input);

    let unpadded = large_permission_request(&tool_input, "");
    let submitted_unpadded = encoded_bytes(&unpadded);
    let padding = PAYLOAD_BOUND - (submitted_unpadded + overhead);
    assert!((1..ID_BOUND - 2).contains(&padding), "padding {padding}");

    let at_bound = large_permission_request(&tool_input, &"p".repeat(padding));
    assert!(encoded_bytes(&at_bound) < PAYLOAD_BOUND);
    assert_eq!(check_payload(&at_bound), vec![]);

    let over_bound = large_permission_request(&tool_input, &"p".repeat(padding + 1));
    assert!(encoded_bytes(&over_bound) < PAYLOAD_BOUND);
    assert_eq!(
        check_payload(&over_bound),
        vec![over_bytes("payload", PAYLOAD_BOUND + 1, PAYLOAD_BOUND)]
    );
    assert_eq!(
        check_observation_row(&observation_row(&over_bound, None)),
        vec![over_bytes("payload", PAYLOAD_BOUND + 1, PAYLOAD_BOUND)]
    );
}

#[test]
fn tool_input_without_escapes_keeps_its_submitted_size_when_stored() {
    let escaped = json!({"command": "\"".repeat(8_185)});
    let plain = json!({"command": "c".repeat(8_185)});
    assert_eq!(encoded_bytes(&escaped), LONG_BOUND);
    assert_eq!(encoded_bytes(&plain), LONG_BOUND / 2 + 7);

    let escaped_payload = large_permission_request(&escaped, &"p".repeat(3_072));
    assert!(encoded_bytes(&escaped_payload) < PAYLOAD_BOUND);
    let stored = encoded_bytes(&escaped_payload) + tool_input_text_overhead(&escaped);
    assert!(stored > PAYLOAD_BOUND);
    assert_eq!(
        check_payload(&escaped_payload),
        vec![over_bytes("payload", stored, PAYLOAD_BOUND)]
    );

    let multibyte = json!({"command": "é".repeat(8_184)});
    assert_eq!(tool_input_text_overhead(&multibyte), 6);
    assert_eq!(
        check_payload(&large_permission_request(&multibyte, &"p".repeat(3_072))),
        vec![]
    );
    assert_eq!(
        check_payload(&large_permission_request(&plain, &"p".repeat(3_072))),
        vec![]
    );
}

#[test]
fn tool_input_field_bound_uses_the_submitted_value() {
    let at_bound = json!({"command": "\"".repeat(8_185)});
    let over_bound = json!({"command": format!("{}a", "\"".repeat(8_185))});
    let payload = |tool_input: &Value| json!({"type": "claude_permission_denied", "tool_name": "Bash", "tool_use_id": "toolu_01", "tool_input": tool_input});
    assert_eq!(check_payload(&payload(&at_bound)), vec![]);
    assert_eq!(
        check_payload(&payload(&over_bound)),
        vec![over_bytes("payload.tool_input", LONG_BOUND + 1, LONG_BOUND)]
    );
}

#[test]
fn observation_integers_follow_number_is_safe_integer() {
    for text in ["42.0", "4.2e1", "-0.0", "9007199254740991.0"] {
        let integral: Value = serde_json::from_str(text).expect("JSON number");
        assert_eq!(
            check_observation_payload(&json!({
                "type": "claude_model_switch",
                "from_model": "a",
                "to_model": "b",
                "source": "c",
                "context_tokens": integral,
            })),
            vec![],
            "{text}"
        );
    }
    for text in ["42.5", "-1.0", "9007199254740992.0", "1e300"] {
        let invalid: Value = serde_json::from_str(text).expect("JSON number");
        assert_eq!(
            check_observation_payload(&json!({
                "type": "claude_model_switch",
                "from_model": "a",
                "to_model": "b",
                "source": "c",
                "context_tokens": invalid,
            })),
            vec![violation(
                "payload.context_tokens",
                ViolationKind::WrongKind(Kind::Integer)
            )],
            "{text}"
        );
    }
}
