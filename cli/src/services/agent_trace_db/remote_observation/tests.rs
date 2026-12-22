use serde_json::{json, Map, Value};

use crate::services::agent_trace_db::AgentObservationPayload;
use crate::services::agent_trace_export::control_plane_contract::check_observation_payload;

const OBSERVATIONS_EXTENDED_FIXTURE: &str = include_str!(
    "../../agent_trace_export/fixtures/control_plane/agent_observations_extended.jsonl"
);

const OBSERVATIONS_NEW_TYPES_FIXTURE: &str = include_str!(
    "../../agent_trace_export/fixtures/control_plane/agent_observations_new_types.jsonl"
);

const ID_BOUND: usize = 3_074;
const LONG_BOUND: usize = 16_384;
const NESTED_BOUND: usize = 16_384;
const ELEMENTS: usize = 64;
const PAYLOAD_BOUND: usize = 65_536;

fn encoded(value: &Value) -> usize {
    serde_json::to_string(value).expect("JSON").len()
}

fn sized(bytes: usize) -> String {
    let text = format!("€\"{}", "a".repeat(bytes - 7));
    assert_eq!(encoded(&Value::from(text.as_str())), bytes);
    text
}

fn parse(stored: &Value) -> AgentObservationPayload {
    let payload: AgentObservationPayload =
        serde_json::from_value(stored.clone()).expect("stored payload should deserialize");
    assert_eq!(
        serde_json::to_value(&payload).expect("JSON"),
        *stored,
        "stored payload should round-trip"
    );
    payload
}

fn remote(stored: &Value) -> Option<Value> {
    parse(stored)
        .to_remote()
        .map(|payload| serde_json::to_value(payload).expect("remote JSON"))
}

fn remote_conforming(stored: &Value) -> Value {
    let remote = remote(stored).expect("exportable payload");
    assert_eq!(check_observation_payload(&remote), [], "{remote}");
    remote
}

fn with(mut payload: Value, field: &str, value: Value) -> Value {
    payload[field] = value;
    payload
}

fn without(mut payload: Value, field: &str) -> Value {
    payload.as_object_mut().expect("object").remove(field);
    payload
}

fn stored_bytes(payload: &Value) -> usize {
    let mut object = payload.as_object().expect("object").clone();
    if let Some(input) = object.get_mut("tool_input") {
        *input = Value::String(input.to_string());
    }
    encoded(&Value::Object(object))
}

#[test]
fn remote_observation_vendored_control_plane_payloads_round_trip_unchanged() {
    let fixtures: Vec<Value> = OBSERVATIONS_EXTENDED_FIXTURE
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("fixture JSON"))
        .collect();
    assert_eq!(fixtures.len(), 9);

    for fixture in fixtures {
        let mut payload: Map<String, Value> = fixture["metadata_only"]
            .as_object()
            .expect("metadata")
            .clone();
        payload.extend(fixture["content"].as_object().expect("content").clone());
        if payload["type"] == "claude_permission_denied" {
            payload.entry("reason").or_insert_with(|| json!("denied"));
        }
        let payload = Value::Object(payload);

        assert_eq!(remote_conforming(&payload), payload);
    }
}

#[test]
fn remote_observation_payloads_without_new_fields_stay_byte_identical_past_new_bounds() {
    let long = "x".repeat(70_000);
    for stored in [
        json!({"type": "claude_session_start", "source": "startup", "model_id": long}),
        json!({"type": "claude_model_switch", "from_model": long, "to_model": "b", "source": "c"}),
        json!({"type": "claude_session_end", "reason": long}),
        json!({"type": "claude_pre_compact", "trigger": long}),
        json!({"type": "claude_post_compact", "trigger": "auto"}),
        json!({"type": "claude_permission_request", "tool_name": long, "permission_mode": "nope"}),
        json!({"type": "claude_permission_denied", "tool_name": "Bash", "tool_use_id": "t", "reason": long}),
        json!({"type": "claude_subagent_start", "agent_type": long}),
        json!({"type": "claude_subagent_stop"}),
        json!({"type": "claude_model_usage", "message_id": long, "iterations": vec![json!({"input_tokens": 1}); 100]}),
        json!({"type": "claude_model_invocation_time", "message_id": "m", "invocation_at_ms": 1}),
    ] {
        let payload = parse(&stored);
        let remote = payload.to_remote().expect("exportable payload");
        assert_eq!(
            serde_json::to_string(&remote).expect("JSON"),
            serde_json::to_string(&payload).expect("JSON"),
        );
    }
}

fn new_type_payloads() -> Vec<Value> {
    OBSERVATIONS_NEW_TYPES_FIXTURE
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let fixture: Value = serde_json::from_str(line).expect("fixture JSON");
            let mut payload = fixture["metadata_only"]
                .as_object()
                .expect("metadata")
                .clone();
            payload.extend(fixture["content"].as_object().expect("content").clone());
            Value::Object(payload)
        })
        .collect()
}

fn new_type_payload(observation_type: &str) -> Value {
    new_type_payloads()
        .into_iter()
        .find(|payload| payload["type"] == observation_type)
        .expect("vendored payload for the type")
}

#[test]
fn remote_observation_vendored_new_type_payloads_round_trip_unchanged() {
    let payloads = new_type_payloads();
    let types: Vec<&str> = payloads
        .iter()
        .map(|payload| payload["type"].as_str().expect("type"))
        .collect();
    assert_eq!(
        types,
        [
            "claude_stop",
            "claude_user_prompt_submit",
            "claude_config_change",
            "claude_cwd_changed",
            "claude_pre_skill_shell_command",
            "claude_task_created",
            "claude_task_completed",
            "claude_notification",
            "claude_setup",
        ]
    );
    for payload in payloads {
        assert_eq!(remote_conforming(&payload), payload);
    }
}

#[test]
fn remote_observation_new_types_with_only_required_fields_export() {
    for stored in [
        json!({"type": "claude_stop"}),
        json!({"type": "claude_user_prompt_submit"}),
        json!({"type": "claude_config_change", "source": "user_settings"}),
        json!({"type": "claude_cwd_changed", "old_cwd": "/a", "new_cwd": "/b"}),
        json!({"type": "claude_pre_skill_shell_command", "tool_name": "Bash", "tool_use_id": "t:0"}),
        json!({"type": "claude_task_created", "task_id": "1"}),
        json!({"type": "claude_task_completed", "task_id": "1"}),
        json!({"type": "claude_notification", "notification_type": "idle_prompt"}),
        json!({"type": "claude_setup", "trigger": "init"}),
    ] {
        assert_eq!(remote_conforming(&stored), stored);
    }
}

#[test]
fn remote_observation_new_type_required_fields_withhold_the_row_when_empty_or_over_bound() {
    for (observation_type, field, bound) in [
        ("claude_config_change", "source", ID_BOUND),
        ("claude_pre_skill_shell_command", "tool_name", ID_BOUND),
        ("claude_pre_skill_shell_command", "tool_use_id", ID_BOUND),
        ("claude_task_created", "task_id", ID_BOUND),
        ("claude_task_completed", "task_id", ID_BOUND),
        ("claude_notification", "notification_type", ID_BOUND),
        ("claude_setup", "trigger", ID_BOUND),
    ] {
        let payload = new_type_payload(observation_type);

        let at_bound = with(payload.clone(), field, json!(sized(bound)));
        assert_eq!(remote_conforming(&at_bound), at_bound, "{field}");

        let over = with(payload.clone(), field, json!(sized(bound + 1)));
        assert_eq!(remote(&over), None, "{observation_type}.{field} over");
        assert_ne!(check_observation_payload(&over), [], "{field}");

        let empty = with(payload, field, json!(""));
        assert_eq!(remote(&empty), None, "{observation_type}.{field} empty");
    }
}

#[test]
fn remote_observation_new_type_optional_strings_keep_their_bound_and_drop_one_byte_over() {
    for (observation_type, field, bound) in [
        ("claude_stop", "permission_mode", ID_BOUND),
        ("claude_stop", "effort_level", ID_BOUND),
        ("claude_stop", "prompt_id", ID_BOUND),
        ("claude_user_prompt_submit", "prompt_id", ID_BOUND),
        ("claude_user_prompt_submit", "session_title", LONG_BOUND),
        ("claude_user_prompt_submit", "permission_mode", ID_BOUND),
        ("claude_config_change", "file_path", LONG_BOUND),
        ("claude_config_change", "prompt_id", ID_BOUND),
        ("claude_cwd_changed", "prompt_id", ID_BOUND),
        ("claude_pre_skill_shell_command", "command_name", ID_BOUND),
        ("claude_pre_skill_shell_command", "command_source", ID_BOUND),
        ("claude_pre_skill_shell_command", "invoked_by", ID_BOUND),
        (
            "claude_pre_skill_shell_command",
            "permission_mode",
            ID_BOUND,
        ),
        ("claude_pre_skill_shell_command", "effort_level", ID_BOUND),
        ("claude_pre_skill_shell_command", "prompt_id", ID_BOUND),
        ("claude_task_created", "task_subject", LONG_BOUND),
        ("claude_task_created", "task_description", LONG_BOUND),
        ("claude_task_created", "teammate_name", ID_BOUND),
        ("claude_task_created", "team_name", ID_BOUND),
        ("claude_task_created", "prompt_id", ID_BOUND),
        ("claude_task_completed", "task_subject", LONG_BOUND),
        ("claude_task_completed", "task_description", LONG_BOUND),
        ("claude_task_completed", "teammate_name", ID_BOUND),
        ("claude_task_completed", "team_name", ID_BOUND),
        ("claude_task_completed", "prompt_id", ID_BOUND),
        ("claude_notification", "message", LONG_BOUND),
        ("claude_notification", "title", LONG_BOUND),
        ("claude_notification", "prompt_id", ID_BOUND),
        ("claude_setup", "prompt_id", ID_BOUND),
    ] {
        let payload = new_type_payload(observation_type);
        let expected_without = without(payload.clone(), field);

        let at_bound = with(payload.clone(), field, json!(sized(bound)));
        assert_eq!(
            remote_conforming(&at_bound),
            at_bound,
            "{observation_type}.{field}"
        );

        let over = with(payload.clone(), field, json!(sized(bound + 1)));
        assert_eq!(
            remote_conforming(&over),
            expected_without,
            "{observation_type}.{field} over"
        );

        let empty = with(payload, field, json!(""));
        assert_eq!(
            remote_conforming(&empty),
            expected_without,
            "{observation_type}.{field} empty"
        );
    }
}

#[test]
fn remote_observation_cwd_changed_paths_are_independently_optional_remotely() {
    let valid = json!({
        "type": "claude_cwd_changed",
        "old_cwd": "/home/fixture/project",
        "new_cwd": "/home/fixture/project/sub",
        "prompt_id": "p-1",
    });
    assert_eq!(remote_conforming(&valid), valid);

    let at_bound = with(
        with(valid.clone(), "old_cwd", json!(sized(LONG_BOUND))),
        "new_cwd",
        json!(sized(LONG_BOUND)),
    );
    assert_eq!(remote_conforming(&at_bound), at_bound);

    let over = || json!(sized(LONG_BOUND + 1));
    for (stored, expected) in [
        (
            with(valid.clone(), "old_cwd", over()),
            without(valid.clone(), "old_cwd"),
        ),
        (
            with(valid.clone(), "new_cwd", over()),
            without(valid.clone(), "new_cwd"),
        ),
        (
            with(with(valid.clone(), "old_cwd", over()), "new_cwd", over()),
            json!({"type": "claude_cwd_changed", "prompt_id": "p-1"}),
        ),
        (
            with(valid.clone(), "old_cwd", json!("")),
            without(valid.clone(), "old_cwd"),
        ),
        (
            with(valid.clone(), "new_cwd", json!("")),
            without(valid.clone(), "new_cwd"),
        ),
        (
            with(
                with(valid.clone(), "old_cwd", json!("")),
                "new_cwd",
                json!(""),
            ),
            json!({"type": "claude_cwd_changed", "prompt_id": "p-1"}),
        ),
        (
            with(with(valid.clone(), "old_cwd", over()), "new_cwd", json!("")),
            json!({"type": "claude_cwd_changed", "prompt_id": "p-1"}),
        ),
    ] {
        assert_eq!(remote_conforming(&stored), expected, "{expected}");
    }

    let over_prompt = with(valid.clone(), "prompt_id", json!(sized(ID_BOUND + 1)));
    assert_eq!(remote_conforming(&over_prompt), without(valid, "prompt_id"));
}

#[test]
fn remote_observation_pre_skill_shell_command_tool_input_over_the_long_bound_is_truncated() {
    let payload = new_type_payload("claude_pre_skill_shell_command");
    let fits = json!({"command": sized(LONG_BOUND - 12)});
    assert_eq!(encoded(&fits), LONG_BOUND);
    let stored = with(payload.clone(), "tool_input", fits);
    assert_eq!(remote_conforming(&stored), stored);

    let over = json!({"command": format!("{}\"€", "a".repeat(LONG_BOUND - 18))});
    assert_eq!(encoded(&over), LONG_BOUND + 1);
    let remote = remote_conforming(&with(payload.clone(), "tool_input", over.clone()));
    let cut = remote["tool_input"]
        .as_str()
        .expect("truncated JSON string");
    assert!(over.to_string().starts_with(cut));
    assert!(encoded(&remote["tool_input"]) <= LONG_BOUND);
    assert_eq!(
        without(remote, "tool_input"),
        without(payload, "tool_input")
    );
}

#[test]
fn remote_observation_stop_nested_values_keep_only_allowlisted_fields_and_omit_invalid_values() {
    let stop = json!({"type": "claude_stop", "stop_hook_active": true});
    let stored = with(
        with(
            stop.clone(),
            "background_tasks",
            json!([{"id": "bg-1", "type": "subagent", "output_file": "/tmp/o", "description": ""}]),
        ),
        "session_crons",
        json!([{"id": "c", "recurring": "yes", "durable": true, "prompt": "p"}]),
    );
    assert_eq!(
        remote_conforming(&stored),
        with(
            with(
                stop.clone(),
                "background_tasks",
                json!([{"id": "bg-1", "type": "subagent"}])
            ),
            "session_crons",
            json!([{"id": "c", "prompt": "p"}]),
        )
    );

    for (field, value) in [
        ("background_tasks", json!({"id": "bg-1"})),
        ("background_tasks", json!(["bg-1"])),
        (
            "session_crons",
            json!(vec![json!({"id": "c"}); ELEMENTS + 1]),
        ),
        (
            "session_crons",
            json!([{"prompt": sized(LONG_BOUND)}, {"prompt": sized(LONG_BOUND)}]),
        ),
    ] {
        assert_eq!(
            remote_conforming(&with(stop.clone(), field, value)),
            stop,
            "{field}"
        );
    }

    let at_elements = with(
        stop.clone(),
        "session_crons",
        json!(vec![json!({"id": "c"}); ELEMENTS]),
    );
    assert_eq!(remote_conforming(&at_elements), at_elements);
}

#[test]
fn remote_observation_new_types_at_every_bound_stay_within_the_payload_bound() {
    let long = || json!(sized(LONG_BOUND));
    let id = || json!(sized(ID_BOUND));
    let crons = json!(vec![json!({"prompt": sized(NESTED_BOUND / 2 - 30)}); 2]);
    let tasks = json!(vec![json!({"command": sized(NESTED_BOUND / 2 - 30)}); 2]);
    for stored in [
        json!({"type": "claude_stop", "stop_hook_active": false, "background_tasks": tasks, "session_crons": crons, "permission_mode": id(), "effort_level": id(), "prompt_id": id()}),
        json!({"type": "claude_user_prompt_submit", "prompt_id": id(), "session_title": long(), "permission_mode": id()}),
        json!({"type": "claude_config_change", "source": id(), "file_path": long(), "prompt_id": id()}),
        json!({"type": "claude_cwd_changed", "old_cwd": long(), "new_cwd": long(), "prompt_id": id()}),
        json!({"type": "claude_pre_skill_shell_command", "tool_name": id(), "tool_use_id": id(), "tool_input": long(), "command_name": id(), "command_source": id(), "invoked_by": id(), "permission_mode": id(), "effort_level": id(), "prompt_id": id()}),
        json!({"type": "claude_task_created", "task_id": id(), "task_subject": long(), "task_description": long(), "teammate_name": id(), "team_name": id(), "prompt_id": id()}),
        json!({"type": "claude_task_completed", "task_id": id(), "task_subject": long(), "task_description": long(), "teammate_name": id(), "team_name": id(), "prompt_id": id()}),
        json!({"type": "claude_notification", "notification_type": id(), "message": long(), "title": long(), "prompt_id": id()}),
        json!({"type": "claude_setup", "trigger": id(), "prompt_id": id()}),
    ] {
        let remote = remote_conforming(&stored);
        assert_eq!(remote, stored);
        assert!(stored_bytes(&remote) <= PAYLOAD_BOUND, "{}", stored["type"]);
    }
}

#[test]
fn remote_observation_new_strings_keep_their_bound_and_drop_one_byte_over() {
    let start = json!({"type": "claude_session_start", "source": "startup"});
    let at_bounds = with(
        with(
            with(start.clone(), "cwd", json!(sized(LONG_BOUND))),
            "prompt_id",
            json!(sized(ID_BOUND)),
        ),
        "permission_mode",
        json!(sized(ID_BOUND)),
    );
    assert_eq!(remote_conforming(&at_bounds), at_bounds);

    for (field, bytes) in [
        ("cwd", LONG_BOUND + 1),
        ("session_title", LONG_BOUND + 1),
        ("prompt_id", ID_BOUND + 1),
        ("sce_version", ID_BOUND + 1),
        ("permission_mode", ID_BOUND + 1),
    ] {
        let stored = with(
            with(start.clone(), field, json!(sized(bytes))),
            "agent_type",
            json!("Plan"),
        );
        assert_eq!(
            remote_conforming(&stored),
            with(start.clone(), "agent_type", json!("Plan")),
            "{field}"
        );
    }

    for (stored, field) in [
        (
            json!({"type": "claude_pre_compact", "trigger": "auto", "custom_instructions": ""}),
            "custom_instructions",
        ),
        (
            json!({"type": "claude_post_compact", "trigger": "auto", "compact_summary": sized(LONG_BOUND + 1)}),
            "compact_summary",
        ),
        (
            json!({"type": "claude_subagent_stop", "agent_transcript_path": sized(LONG_BOUND + 1)}),
            "agent_transcript_path",
        ),
        (
            json!({"type": "claude_session_end", "reason": "other", "prompt_id": ""}),
            "prompt_id",
        ),
    ] {
        assert_eq!(
            remote_conforming(&stored),
            without(stored.clone(), field),
            "{field}"
        );
    }
}

#[test]
fn remote_observation_numbers_keep_only_valid_kinds() {
    let start = json!({"type": "claude_session_start", "source": "resume"});
    let valid = with(
        with(
            with(
                with(
                    start.clone(),
                    "context_tokens",
                    json!(9_007_199_254_740_991_u64),
                ),
                "seconds_since_last_response",
                json!(1.5),
            ),
            "estimated_cache_write_usd",
            json!(0),
        ),
        "prompt_cache_likely_expired",
        json!(false),
    );
    assert_eq!(remote_conforming(&valid), valid);

    for (field, value) in [
        ("context_tokens", json!(9_007_199_254_740_992_u64)),
        ("context_tokens", json!(-1)),
        ("context_tokens", json!(2.5)),
        ("seconds_since_last_response", json!(-0.5)),
        ("estimated_cache_write_usd", json!(-1)),
    ] {
        assert_eq!(
            remote_conforming(&with(start.clone(), field, value.clone())),
            start,
            "{field} {value}"
        );
    }

    let switch = json!({
        "type": "claude_model_switch",
        "from_model": "a",
        "to_model": "b",
        "source": "command",
        "context_tokens": -3,
        "prompt_cache_warm": false,
        "estimated_cache_write_usd": 0.1723,
    });
    assert_eq!(
        remote_conforming(&switch),
        without(switch.clone(), "context_tokens")
    );
}

#[test]
fn remote_observation_integral_floats_are_safe_integers_normalized_to_integers() {
    for (text, expected) in [
        ("42.0", "42"),
        ("4.2e1", "42"),
        ("9007199254740991.0", "9007199254740991"),
    ] {
        let stored: Value = serde_json::from_str(&format!(
            r#"{{"type":"claude_model_switch","from_model":"a","to_model":"b","source":"c","context_tokens":{text}}}"#
        ))
        .expect("stored JSON");

        let remote = serde_json::to_string(&parse(&stored).to_remote().expect("remote"))
            .expect("remote JSON");

        assert_eq!(
            remote,
            format!(
                r#"{{"type":"claude_model_switch","from_model":"a","to_model":"b","source":"c","context_tokens":{expected}}}"#
            )
        );
        assert_eq!(
            check_observation_payload(&serde_json::from_str(&remote).expect("JSON")),
            []
        );
    }

    for text in ["42.5", "-1.0", "9007199254740992.0", "1e300"] {
        let stored: Value = serde_json::from_str(&format!(
            r#"{{"type":"claude_session_start","source":"startup","context_tokens":{text}}}"#
        ))
        .expect("stored JSON");
        assert_eq!(
            remote_conforming(&stored),
            json!({"type": "claude_session_start", "source": "startup"}),
            "{text}"
        );
    }
}

#[test]
fn remote_observation_tool_input_over_the_long_bound_becomes_a_truncated_json_string() {
    let denied = json!({
        "type": "claude_permission_denied",
        "tool_name": "Bash",
        "tool_use_id": "toolu_1",
        "reason": "no",
    });
    let fits = json!({"command": sized(LONG_BOUND - 12)});
    assert_eq!(encoded(&fits), LONG_BOUND);
    let stored = with(denied.clone(), "tool_input", fits);
    assert_eq!(remote_conforming(&stored), stored);

    let over = json!({"command": format!("{}\"€", "a".repeat(LONG_BOUND - 18))});
    assert_eq!(encoded(&over), LONG_BOUND + 1);
    let remote = remote_conforming(&with(denied.clone(), "tool_input", over.clone()));
    let cut = remote["tool_input"]
        .as_str()
        .expect("truncated JSON string");
    assert!(over.to_string().starts_with(cut));
    assert!(encoded(&remote["tool_input"]) <= LONG_BOUND);
    assert!(cut.len() > LONG_BOUND / 2);

    let text = format!("{}é", "a".repeat(LONG_BOUND - 3));
    let remote = remote_conforming(&with(denied, "tool_input", json!(text)));
    assert_eq!(remote["tool_input"], json!("a".repeat(LONG_BOUND - 3)));
}

#[test]
fn remote_observation_nested_values_keep_only_allowlisted_valid_fields() {
    let request = json!({
        "type": "claude_permission_request",
        "tool_name": "Bash",
        "permission_suggestions": [
            {
                "type": "addRules",
                "behavior": "allow",
                "mode": 5,
                "destination": "session",
                "secret": "s",
                "rules": [{"toolName": "Bash", "ruleContent": "pnpm test", "secret": 1}],
                "directories": ["/repo"],
            },
            {"type": "setMode", "mode": "acceptEdits", "rules": [{"toolName": ""}]},
            {"directories": ["/a", ""]},
        ],
        "mcp_server": {"name": "dash0", "source": "user", "url": "https://secret"},
    });
    assert_eq!(
        remote_conforming(&request),
        json!({
            "type": "claude_permission_request",
            "tool_name": "Bash",
            "permission_suggestions": [
                {
                    "type": "addRules",
                    "behavior": "allow",
                    "destination": "session",
                    "rules": [{"toolName": "Bash", "ruleContent": "pnpm test"}],
                    "directories": ["/repo"],
                },
                {"type": "setMode", "mode": "acceptEdits", "rules": [{}]},
                {},
            ],
            "mcp_server": {"name": "dash0", "source": "user"},
        })
    );

    let stop = json!({
        "type": "claude_subagent_stop",
        "agent_type": "Explore",
        "background_tasks": [{
            "id": "bg-1",
            "type": "shell",
            "status": "running",
            "agent_type": "Explore",
            "server": "srv",
            "tool": "Bash",
            "name": sized(ID_BOUND + 1),
            "description": sized(LONG_BOUND + 1),
            "command": "pnpm test",
            "pid": 42,
        }],
        "session_crons": [{"id": "c", "schedule": "* * * * *", "recurring": "yes", "prompt": "p", "owner": "x"}],
    });
    assert_eq!(
        remote_conforming(&stop),
        json!({
            "type": "claude_subagent_stop",
            "agent_type": "Explore",
            "background_tasks": [{
                "id": "bg-1",
                "type": "shell",
                "status": "running",
                "agent_type": "Explore",
                "server": "srv",
                "tool": "Bash",
                "command": "pnpm test",
            }],
            "session_crons": [{"id": "c", "schedule": "* * * * *", "prompt": "p"}],
        })
    );
}

#[test]
fn remote_observation_invalid_or_over_bound_nested_values_are_omitted_whole() {
    let request = json!({"type": "claude_permission_request", "tool_name": "Bash"});
    for (field, value) in [
        ("mcp_server", json!("dash0")),
        ("mcp_server", json!({"url": "https://secret"})),
        ("mcp_server", json!({"name": ""})),
        ("permission_suggestions", json!({"type": "addRules"})),
        (
            "permission_suggestions",
            json!([{"type": "addRules"}, "setMode"]),
        ),
        (
            "permission_suggestions",
            json!(vec![json!({"type": "addRules"}); ELEMENTS + 1]),
        ),
    ] {
        assert_eq!(
            remote_conforming(&with(request.clone(), field, value.clone())),
            request,
            "{field} {value}"
        );
    }

    let rules = vec![json!({"toolName": "Bash"}); ELEMENTS + 1];
    assert_eq!(
        remote_conforming(&with(
            request.clone(),
            "permission_suggestions",
            json!([{"type": "addRules", "rules": rules}]),
        )),
        with(
            request.clone(),
            "permission_suggestions",
            json!([{"type": "addRules"}])
        )
    );

    let stop = json!({"type": "claude_subagent_stop"});
    let tasks = vec![json!({"id": "bg"}); ELEMENTS];
    let stored = with(stop.clone(), "background_tasks", json!(tasks));
    assert_eq!(remote_conforming(&stored), stored);
    let tasks = vec![json!({"id": "bg"}); ELEMENTS + 1];
    assert_eq!(
        remote_conforming(&with(stop.clone(), "background_tasks", json!(tasks))),
        stop
    );

    let description = sized(LONG_BOUND / 2);
    let one = json!([{"description": description}]);
    let stored = with(
        stop.clone(),
        "session_crons",
        json!([{"prompt": description}]),
    );
    assert_eq!(remote_conforming(&stored), stored);
    let stored = with(stop.clone(), "background_tasks", one);
    assert_eq!(remote_conforming(&stored), stored);
    let two = json!([{"description": description}, {"description": description}]);
    assert!(encoded(&two) > NESTED_BOUND);
    assert_eq!(
        remote_conforming(&with(stop.clone(), "background_tasks", two)),
        stop
    );
}

#[test]
fn remote_observation_payload_bound_is_measured_on_the_stored_tool_input_text() {
    let stored = json!({
        "type": "claude_permission_denied",
        "tool_name": "a".repeat(40_000),
        "tool_use_id": "toolu_1",
        "reason": "no",
        "tool_input": {"c": "\"".repeat(7_000)},
        "effort_level": "high",
    });
    assert!(encoded(&stored) < PAYLOAD_BOUND);
    assert!(stored_bytes(&stored) > PAYLOAD_BOUND);

    assert_eq!(
        remote(&stored).expect("exportable"),
        without(stored.clone(), "tool_input")
    );
}

#[test]
fn remote_observation_payload_bound_keeps_an_exact_fit_and_drops_one_byte_over() {
    let base = json!({
        "type": "claude_session_start",
        "source": "startup",
        "model_id": "",
        "cwd": sized(LONG_BOUND),
        "prompt_id": "p-1",
    });
    let padding = PAYLOAD_BOUND - stored_bytes(&base);
    let fits = with(base.clone(), "model_id", json!("m".repeat(padding)));
    assert_eq!(stored_bytes(&fits), PAYLOAD_BOUND);
    assert_eq!(remote(&fits).expect("exportable"), fits);

    let over = with(base, "model_id", json!("m".repeat(padding + 1)));
    assert_eq!(remote(&over).expect("exportable"), without(over, "cwd"));
}

#[test]
fn remote_observation_payload_bound_drops_largest_content_first_then_by_name() {
    let tie = json!({
        "type": "claude_session_start",
        "source": "startup",
        "model_id": "m".repeat(40_000),
        "cwd": sized(15_000),
        "session_title": sized(15_000),
        "agent_type": "Plan",
    });
    assert!(stored_bytes(&tie) > PAYLOAD_BOUND);
    assert_eq!(remote(&tie).expect("exportable"), without(tie, "cwd"));

    let stop = json!({
        "type": "claude_subagent_stop",
        "agent_type": "a".repeat(46_000),
        "agent_transcript_path": "/home/fixture/agent.jsonl",
        "background_tasks": [{"description": sized(15_000)}],
        "session_crons": [{"prompt": sized(5_000)}],
        "effort_level": "high",
    });
    assert!(stored_bytes(&stop) > PAYLOAD_BOUND);
    let remote_stop = remote(&stop).expect("exportable");
    assert_eq!(remote_stop, without(stop.clone(), "background_tasks"));
    assert!(stored_bytes(&remote_stop) <= PAYLOAD_BOUND);
}

#[test]
fn remote_observation_payload_bound_never_drops_existing_or_metadata_fields() {
    let stored = json!({
        "type": "claude_subagent_stop",
        "agent_type": "a".repeat(70_000),
        "agent_transcript_path": "/home/fixture/agent.jsonl",
        "stop_hook_active": true,
        "effort_level": "high",
        "background_tasks": [{"id": "bg", "command": "pnpm test"}],
        "session_crons": [{"id": "c"}],
        "prompt_id": "p-1",
    });

    assert_eq!(
        remote(&stored).expect("exportable"),
        json!({
            "type": "claude_subagent_stop",
            "agent_type": "a".repeat(70_000),
            "stop_hook_active": true,
            "effort_level": "high",
            "prompt_id": "p-1",
        })
    );
}

fn shared_turn(turn_id: &str) -> Value {
    json!({"harness": "codex", "thread_id": "child-thread", "turn_id": turn_id})
}

#[test]
fn shared_lifecycle_remote_projection_keeps_bounded_fields_and_drops_denial_reason() {
    let unchanged = [
        json!({"type": "session_started", "source": "startup", "model_id": "gpt-6-luna"}),
        json!({"type": "session_ended", "reason": "logout"}),
        json!({"type": "model_changed", "from_model": "a", "to_model": "b", "source": "user"}),
        json!({"type": "subagent_started", "agent_type": "explorer", "turn": shared_turn("t1")}),
        json!({"type": "subagent_ended", "agent_type": "explorer", "turn": shared_turn("t1")}),
        json!({"type": "compaction_started", "trigger": "auto", "turn": shared_turn("t1")}),
        json!({"type": "compaction_ended", "trigger": "auto"}),
        json!({"type": "permission_requested", "tool_name": "Bash", "tool_call_id": "call_1", "permission_mode": "default"}),
        json!({"type": "working_directory_changed", "old_cwd": "/a", "new_cwd": "/b"}),
        json!({"type": "session_started"}),
        json!({"type": "session_ended"}),
        json!({"type": "model_changed"}),
        json!({"type": "subagent_started"}),
        json!({"type": "subagent_ended"}),
        json!({"type": "compaction_started"}),
        json!({"type": "compaction_ended"}),
        json!({"type": "permission_requested", "tool_name": "Bash"}),
        json!({"type": "permission_denied", "tool_name": "Bash"}),
        json!({"type": "working_directory_changed"}),
    ];
    for stored in unchanged {
        assert_eq!(remote(&stored), Some(stored.clone()), "{stored}");
    }

    assert_eq!(
        remote(
            &json!({"type": "permission_denied", "tool_name": "Bash", "tool_call_id": "call_1", "reason": "secret path", "permission_mode": "auto"})
        ),
        Some(
            json!({"type": "permission_denied", "tool_name": "Bash", "tool_call_id": "call_1", "permission_mode": "auto"})
        )
    );
}

#[test]
fn shared_lifecycle_remote_projection_withholds_rows_with_invalid_required_identity() {
    for type_name in ["permission_requested", "permission_denied"] {
        let at_bound = json!({"type": type_name, "tool_name": sized(ID_BOUND)});
        assert_eq!(remote(&at_bound), Some(at_bound.clone()), "{type_name}");
        for tool_name in [String::new(), sized(ID_BOUND + 1)] {
            let stored = json!({"type": type_name, "tool_name": tool_name});
            assert_eq!(remote(&stored), None, "{type_name}");
        }
    }
    for type_name in ["subagent_started", "compaction_ended"] {
        for turn_id in [String::new(), sized(ID_BOUND + 1)] {
            let stored = json!({"type": type_name, "turn": shared_turn(&turn_id)});
            assert_eq!(remote(&stored), None, "{type_name}");
        }
    }
}

#[test]
fn shared_lifecycle_remote_projection_omits_empty_or_over_bound_optional_strings() {
    let id_cases = [
        ("session_started", "source"),
        ("session_started", "model_id"),
        ("session_ended", "reason"),
        ("model_changed", "to_model"),
        ("subagent_ended", "agent_type"),
        ("compaction_started", "trigger"),
        ("permission_requested", "tool_call_id"),
        ("permission_denied", "permission_mode"),
    ];
    for (type_name, field) in id_cases {
        let base = minimal_shared(type_name);
        let at_bound = with(base.clone(), field, Value::from(sized(ID_BOUND)));
        assert_eq!(
            remote(&at_bound),
            Some(at_bound.clone()),
            "{type_name}.{field}"
        );
        for value in [String::new(), sized(ID_BOUND + 1)] {
            let stored = with(base.clone(), field, Value::from(value));
            assert_eq!(remote(&stored), Some(base.clone()), "{type_name}.{field}");
        }
    }
    for field in ["old_cwd", "new_cwd"] {
        let base = json!({"type": "working_directory_changed"});
        let at_bound = with(base.clone(), field, Value::from(sized(LONG_BOUND)));
        assert_eq!(remote(&at_bound), Some(at_bound.clone()), "{field}");
        for value in [String::new(), sized(LONG_BOUND + 1)] {
            let stored = with(base.clone(), field, Value::from(value));
            assert_eq!(remote(&stored), Some(base.clone()), "{field}");
        }
    }
}

fn minimal_shared(type_name: &str) -> Value {
    match type_name {
        "permission_requested" | "permission_denied" => {
            json!({"type": type_name, "tool_name": "Bash"})
        }
        _ => json!({"type": type_name}),
    }
}

#[test]
fn session_usage_reported_remote_projection_keeps_safe_counters_and_omits_unsafe_ones() {
    let in_bounds = json!({"type": "session_usage_reported", "tokens": {
        "input_tokens": 9_007_199_254_740_991_u64,
        "output_tokens": 7,
        "cache_read_tokens": 384,
        "cache_write_tokens": 0,
        "reasoning_tokens": 0
    }});
    assert_eq!(remote(&in_bounds), Some(in_bounds.clone()));

    let empty = json!({"type": "session_usage_reported", "tokens": {}});
    assert_eq!(remote(&empty), Some(empty.clone()));

    for unsafe_value in [9_007_199_254_740_992_u64, u64::MAX] {
        for field in [
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "reasoning_tokens",
            "total_tokens",
        ] {
            let mut stored =
                json!({"type": "session_usage_reported", "tokens": {"output_tokens": 7}});
            stored["tokens"][field] = json!(unsafe_value);
            let mut expected =
                json!({"type": "session_usage_reported", "tokens": {"output_tokens": 7}});
            if field == "output_tokens" {
                expected["tokens"] = json!({});
            }
            assert_eq!(remote(&stored), Some(expected), "{field}={unsafe_value}");
        }
    }
}
