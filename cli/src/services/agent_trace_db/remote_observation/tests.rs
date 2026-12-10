use serde_json::{json, Map, Value};

use crate::services::agent_trace_db::AgentObservationPayload;
use crate::services::agent_trace_export::control_plane_contract::check_observation_payload;

const OBSERVATIONS_EXTENDED_FIXTURE: &str = include_str!(
    "../../agent_trace_export/fixtures/control_plane/agent_observations_extended.jsonl"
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

#[test]
fn remote_observation_new_types_stay_withheld() {
    for stored in [
        json!({"type": "claude_stop"}),
        json!({"type": "claude_user_prompt_submit", "prompt_id": "p"}),
        json!({"type": "claude_setup", "trigger": "init"}),
    ] {
        assert_eq!(remote(&stored), None, "{stored}");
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
