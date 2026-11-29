#![allow(
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use opentelemetry_proto::tonic::trace::v1::status::StatusCode;

use super::observe::{HookEvent, ToolStart};
use super::test_support::*;

const OPUS: &str = "claude-opus-4-5";

fn status(span: &opentelemetry_proto::tonic::trace::v1::Span) -> i32 {
    span.status.as_ref().expect("status").code
}

#[test]
#[allow(clippy::too_many_lines)]
fn turn_chat_and_tool_spans_form_one_tree_with_tokens_only_on_chat() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&user_line(11, "p1", "go"));
    h.observe(
        &HookEvent::ToolStart(ToolStart {
            tool_use_id: "t_ok".to_string(),
            tool_name: "Bash".to_string(),
            agent_id: None,
            skill_name: None,
        }),
        12,
    );
    h.observe(&tool_end("t_ok", "Bash", None, false), 13);
    h.observe(&tool_start("t_bad", "Edit", None), 13);
    h.observe(&tool_end("t_bad", "Edit", None, true), 14);
    h.observe(&tool_start("t_mcp", "mcp__github__create_issue", None), 14);
    h.observe(
        &tool_end("t_mcp", "mcp__github__create_issue", None, false),
        15,
    );
    h.observe(
        &HookEvent::ToolStart(ToolStart {
            tool_use_id: "t_skill".to_string(),
            tool_name: "Skill".to_string(),
            agent_id: None,
            skill_name: Some("sce-commit".to_string()),
        }),
        15,
    );
    h.observe(&tool_end("t_skill", "Skill", None, false), 16);
    h.append_main(&simple_call(17, "r1", OPUS, (10, 5, 2, 1)));
    h.append_main(&simple_call(18, "r2", "claude-haiku-4-5", (3, 2, 0, 0)));

    let traces = h.observe(&HookEvent::Stop, 20).traces.expect("traces");
    let all = spans(&traces);
    let turn = &spans_named(&traces, "claude_code.turn")[0];
    assert!(turn.parent_span_id.is_empty());
    assert_eq!(
        (turn.start_time_unix_nano, turn.end_time_unix_nano),
        (ns(10), ns(20))
    );
    for span in &all {
        assert_eq!(span.trace_id, turn.trace_id);
        assert_eq!(
            string_attr(&span.attributes, "session.id").as_deref(),
            Some(SESSION)
        );
        assert_eq!(
            string_attr(&span.attributes, "gen_ai.conversation.id").as_deref(),
            Some(SESSION)
        );
        assert_eq!(
            string_attr(&span.attributes, "vcs.repository.url.full").as_deref(),
            Some(REPOSITORY)
        );
        if span.name.starts_with("chat ") {
            assert_eq!(span.parent_span_id, turn.span_id);
            assert_eq!(
                span.start_time_unix_nano, span.end_time_unix_nano,
                "no fabricated duration"
            );
        } else {
            assert!(
                int_attr(&span.attributes, "gen_ai.usage.input_tokens").is_none(),
                "{} must not carry tokens",
                span.name
            );
        }
    }

    let chats = spans_named(&traces, "chat ");
    assert_eq!(chats.len(), 2);
    let opus = chats
        .iter()
        .find(|s| s.name == format!("chat {OPUS}"))
        .expect("opus chat");
    assert_eq!(
        int_attr(&opus.attributes, "gen_ai.usage.input_tokens"),
        Some(10)
    );
    assert_eq!(
        int_attr(&opus.attributes, "gen_ai.usage.output_tokens"),
        Some(5)
    );
    assert_eq!(
        int_attr(&opus.attributes, "gen_ai.usage.cache_read.input_tokens"),
        Some(2)
    );
    assert_eq!(
        int_attr(&opus.attributes, "gen_ai.usage.cache_creation.input_tokens"),
        Some(1)
    );

    let tools = spans_named(&traces, "execute_tool");
    assert_eq!(tools.len(), 4);
    let by_name = |name: &str| {
        tools
            .iter()
            .find(|s| s.name == format!("execute_tool {name}"))
            .expect("tool")
    };
    assert_eq!(status(by_name("Bash")), StatusCode::Unset as i32);
    assert_eq!(status(by_name("Edit")), StatusCode::Error as i32);
    assert_eq!(
        string_attr(
            &by_name("mcp__github__create_issue").attributes,
            "mcp.server.name"
        )
        .as_deref(),
        Some("github")
    );
    assert_eq!(
        string_attr(&by_name("Skill").attributes, "claude_code.skill.name").as_deref(),
        Some("sce-commit")
    );
    for tool in &tools {
        assert_eq!(tool.parent_span_id, turn.span_id);
    }
    assert_eq!(by_name("Bash").start_time_unix_nano, ns(12));
    assert_eq!(by_name("Bash").end_time_unix_nano, ns(13));
}

#[test]
fn span_ids_are_unique_and_deterministic() {
    let build = || {
        let h = Harness::new();
        h.observe(&HookEvent::UserPromptSubmit, 10);
        h.observe(&tool_start("t1", "Bash", None), 11);
        h.observe(&tool_end("t1", "Bash", None, false), 12);
        h.append_main(&simple_call(13, "r1", OPUS, (1, 1, 1, 1)));
        h.observe(&HookEvent::Stop, 14).traces.expect("traces")
    };
    let a = build();
    assert_eq!(a, build());
    let mut ids: Vec<Vec<u8>> = spans(&a).iter().map(|s| s.span_id.clone()).collect();
    let total = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), total);
    assert!(spans(&a)
        .iter()
        .all(|s| s.span_id.len() == 8 && s.trace_id.len() == 16));
}

#[test]
fn each_turn_gets_its_own_trace() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    let first = h.observe(&HookEvent::Stop, 11).traces.expect("traces");
    h.observe(&HookEvent::UserPromptSubmit, 20);
    let second = h.observe(&HookEvent::Stop, 21).traces.expect("traces");
    assert_ne!(spans(&first)[0].trace_id, spans(&second)[0].trace_id);
    assert_ne!(spans(&first)[0].span_id, spans(&second)[0].span_id);
}

#[test]
fn slash_command_skill_is_recorded_on_the_turn_span() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&format!(
        "{}\n",
        serde_json::json!({
            "type": "user", "timestamp": rfc3339(11), "promptId": "p1",
            "message": {"role": "user", "content": "<command-name>/next-task</command-name>"},
        })
    ));
    h.append_main(&format!(
        "{}\n",
        serde_json::json!({
            "type": "user", "isMeta": true, "timestamp": rfc3339(11), "promptId": "p1",
            "message": {"role": "user", "content": "Base directory for this skill: /x/skills/next-task\n..."},
        })
    ));
    h.append_main(&simple_call(12, "r1", OPUS, (1, 1, 1, 1)));
    let traces = h.observe(&HookEvent::Stop, 13).traces.expect("traces");
    let turn = &spans_named(&traces, "claude_code.turn")[0];
    assert_eq!(
        string_attr(&turn.attributes, "claude_code.skill.name").as_deref(),
        Some("next-task")
    );
}

#[test]
fn a_tool_without_a_start_event_and_an_unfinished_tool_are_still_closed() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.observe(&tool_end("late", "Bash", None, false), 12);
    h.observe(&tool_start("open", "Bash", None), 13);
    let traces = h.observe(&HookEvent::Stop, 20).traces.expect("traces");
    let tools = spans_named(&traces, "execute_tool");
    assert_eq!(tools.len(), 2);
    let open = tools
        .iter()
        .find(|s| s.start_time_unix_nano == ns(13))
        .expect("open tool");
    assert_eq!(open.end_time_unix_nano, ns(20));
}

#[test]
fn subagent_spans_carry_agent_identity_and_chat_children() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    for id in ["a1", "a2"] {
        h.observe(
            &HookEvent::SubagentStart {
                agent_id: id.to_string(),
                agent_type: "Explore".to_string(),
            },
            11,
        );
        h.append_subagent(
            id,
            &simple_call(12, &format!("req_{id}"), OPUS, (4, 2, 0, 0)),
        );
    }
    let turn = h.observe(&HookEvent::Stop, 13).traces.expect("traces");
    let turn_span = spans_named(&turn, "claude_code.turn")[0].clone();

    for id in ["a1", "a2"] {
        let traces = h
            .observe(
                &HookEvent::SubagentStop {
                    agent_id: id.to_string(),
                },
                14,
            )
            .traces
            .expect("traces");
        let agent = &spans_named(&traces, "invoke_agent")[0];
        assert_eq!(agent.name, "invoke_agent Explore");
        assert_eq!(
            string_attr(&agent.attributes, "gen_ai.agent.id").as_deref(),
            Some(id)
        );
        assert_eq!(agent.parent_span_id, turn_span.span_id);
        let chat = &spans_named(&traces, "chat ")[0];
        assert_eq!(chat.parent_span_id, agent.span_id);
        assert_eq!(
            int_attr(&chat.attributes, "gen_ai.usage.input_tokens"),
            Some(4)
        );
    }
}
