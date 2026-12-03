use super::repository::RepositoryAgentTraceDb;
use super::{AgentObservation, AgentObservationPayload};

fn observation(
    agent_id: Option<&str>,
    observed_at_ms: i64,
    payload: AgentObservationPayload,
) -> AgentObservation {
    AgentObservation {
        session_id: String::from("cc_session-a"),
        agent_id: agent_id.map(str::to_string),
        harness: "claude",
        observed_at_ms,
        payload,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn agent_observation_table_round_trips_tagged_json_payloads() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = RepositoryAgentTraceDb::new_at(dir.path().join("agent-trace.db"))
        .await
        .expect("repository database");

    let columns = db
        .query_map("PRAGMA table_info(agent_observations)", (), |row| {
            Ok((row.get::<String>(1)?, row.get::<i64>(3)?))
        })
        .await
        .expect("agent_observations table info");
    let expected_columns = [
        ("id", 0),
        ("observation_id", 1),
        ("session_id", 1),
        ("agent_id", 0),
        ("harness", 1),
        ("observed_at_ms", 1),
        ("payload", 1),
    ]
    .map(|(name, not_null)| (name.to_string(), not_null));
    assert_eq!(columns, expected_columns);
    let recorded = db
        .query_map(
            "SELECT id FROM __sce_migrations WHERE id = '009_agent_observations'",
            (),
            |row| row.get::<String>(0).map_err(Into::into),
        )
        .await
        .expect("migration ledger");
    assert_eq!(recorded.len(), 1);

    let cases = [
        (
            observation(
                None,
                10,
                AgentObservationPayload::ClaudeSessionStart {
                    model_id: Some(String::from("claude/claude-opus-5-5")),
                    source: String::from("startup"),
                },
            ),
            r#"{"type":"claude_session_start","model_id":"claude/claude-opus-5-5","source":"startup"}"#,
        ),
        (
            observation(
                Some("agent-7"),
                0,
                AgentObservationPayload::ClaudeSessionStart {
                    model_id: None,
                    source: String::from("resume"),
                },
            ),
            r#"{"type":"claude_session_start","source":"resume"}"#,
        ),
        (
            observation(
                None,
                25,
                AgentObservationPayload::ClaudeModelSwitch {
                    from_model: String::from("claude/claude-haiku-5-5"),
                    to_model: String::from("claude/claude-sonnet-5-5"),
                    source: String::from("user"),
                },
            ),
            r#"{"type":"claude_model_switch","from_model":"claude/claude-haiku-5-5","to_model":"claude/claude-sonnet-5-5","source":"user"}"#,
        ),
        (
            observation(
                None,
                30,
                AgentObservationPayload::ClaudeSessionEnd {
                    reason: String::from("clear"),
                },
            ),
            r#"{"type":"claude_session_end","reason":"clear"}"#,
        ),
        (
            observation(
                None,
                31,
                AgentObservationPayload::ClaudePreCompact {
                    trigger: String::from("manual"),
                },
            ),
            r#"{"type":"claude_pre_compact","trigger":"manual"}"#,
        ),
        (
            observation(
                None,
                32,
                AgentObservationPayload::ClaudePostCompact {
                    trigger: String::from("auto"),
                },
            ),
            r#"{"type":"claude_post_compact","trigger":"auto"}"#,
        ),
        (
            observation(
                None,
                33,
                AgentObservationPayload::ClaudePermissionRequest {
                    tool_name: String::from("Bash"),
                    permission_mode: Some(String::from("default")),
                },
            ),
            r#"{"type":"claude_permission_request","tool_name":"Bash","permission_mode":"default"}"#,
        ),
        (
            observation(
                None,
                34,
                AgentObservationPayload::ClaudePermissionDenied {
                    tool_name: String::from("Bash"),
                    tool_use_id: String::from("toolu_1"),
                    reason: String::from("Blocked by classifier"),
                    permission_mode: None,
                },
            ),
            r#"{"type":"claude_permission_denied","tool_name":"Bash","tool_use_id":"toolu_1","reason":"Blocked by classifier"}"#,
        ),
        (
            observation(
                Some("agent-9"),
                35,
                AgentObservationPayload::ClaudeSubagentStart {
                    agent_type: Some(String::from("Explore")),
                },
            ),
            r#"{"type":"claude_subagent_start","agent_type":"Explore"}"#,
        ),
        (
            observation(
                Some("agent-9"),
                36,
                AgentObservationPayload::ClaudeSubagentStop { agent_type: None },
            ),
            r#"{"type":"claude_subagent_stop"}"#,
        ),
    ];
    for (input, _) in &cases {
        db.insert_agent_observation(input.clone())
            .await
            .expect("insert agent observation");
    }
    let negative_time = observation(None, -1, cases[1].0.payload.clone());
    assert!(db.insert_agent_observation(negative_time).await.is_err());

    let rows = db
        .query_map(
            "SELECT observation_id, session_id, agent_id, harness, observed_at_ms, payload FROM agent_observations ORDER BY id ASC",
            (),
            |row| {
                let observation_id: String = row.get(0)?;
                assert!(uuid::Uuid::parse_str(&observation_id).is_ok());
                let payload: String = row.get(5)?;
                let stored = AgentObservation {
                    session_id: row.get(1)?,
                    agent_id: row.get(2)?,
                    harness: "claude",
                    observed_at_ms: row.get(4)?,
                    payload: serde_json::from_str(&payload)?,
                };
                Ok((observation_id, row.get::<String>(3)?, stored, payload))
            },
        )
        .await
        .expect("agent_observations rows");
    assert_eq!(rows.len(), cases.len());
    for ((_, harness, stored, payload), (expected, expected_json)) in rows.iter().zip(&cases) {
        assert_eq!(harness, "claude");
        assert_eq!(stored, expected);
        assert_eq!(payload, expected_json);
    }
}
