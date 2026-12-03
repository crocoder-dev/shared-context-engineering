use super::repository::RepositoryAgentTraceDb;
use super::{AgentObservation, AgentObservationPayload};

type StoredObservationRow = (String, String, Option<String>, String, i64, String);

async fn fresh_db(dir: &tempfile::TempDir) -> RepositoryAgentTraceDb {
    RepositoryAgentTraceDb::new_at(dir.path().join("agent-trace.db"))
        .await
        .expect("repository database")
}

async fn stored_rows(db: &RepositoryAgentTraceDb) -> Vec<StoredObservationRow> {
    db.query_map(
        "SELECT observation_id, session_id, agent_id, harness, observed_at_ms, payload FROM agent_observations ORDER BY id ASC",
        (),
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )
    .await
    .expect("agent_observations rows")
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_observation_table_exists_on_fresh_database_under_migration_009() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = fresh_db(&dir).await;

    let columns = db
        .query_map("PRAGMA table_info(agent_observations)", (), |row| {
            Ok((row.get::<String>(1)?, row.get::<i64>(3)?))
        })
        .await
        .expect("agent_observations table info");
    assert_eq!(
        columns,
        vec![
            (String::from("id"), 0),
            (String::from("observation_id"), 1),
            (String::from("session_id"), 1),
            (String::from("agent_id"), 0),
            (String::from("harness"), 1),
            (String::from("observed_at_ms"), 1),
            (String::from("payload"), 1),
        ]
    );

    let recorded = db
        .query_map(
            "SELECT id FROM __sce_migrations WHERE id = '009_agent_observations'",
            (),
            |row| row.get::<String>(0).map_err(Into::into),
        )
        .await
        .expect("migration ledger");
    assert_eq!(recorded, vec![String::from("009_agent_observations")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_observation_payload_round_trips_as_tagged_json() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = fresh_db(&dir).await;

    let cases = [
        (
            AgentObservation {
                session_id: String::from("cc_session-a"),
                agent_id: None,
                harness: "claude",
                observed_at_ms: 10,
                payload: AgentObservationPayload::ClaudeSessionStart {
                    model_id: Some(String::from("claude/claude-opus-5-5")),
                    source: String::from("startup"),
                },
            },
            r#"{"type":"claude_session_start","model_id":"claude/claude-opus-5-5","source":"startup"}"#,
        ),
        (
            AgentObservation {
                session_id: String::from("cc_session-a"),
                agent_id: Some(String::from("agent-7")),
                harness: "claude",
                observed_at_ms: 0,
                payload: AgentObservationPayload::ClaudeSessionStart {
                    model_id: None,
                    source: String::from("resume"),
                },
            },
            r#"{"type":"claude_session_start","source":"resume"}"#,
        ),
        (
            AgentObservation {
                session_id: String::from("cc_session-b"),
                agent_id: None,
                harness: "claude",
                observed_at_ms: 25,
                payload: AgentObservationPayload::ClaudeModelSwitch {
                    from_model: String::from("claude/claude-haiku-5-5"),
                    to_model: String::from("claude/claude-sonnet-5-5"),
                    source: String::from("user"),
                },
            },
            r#"{"type":"claude_model_switch","from_model":"claude/claude-haiku-5-5","to_model":"claude/claude-sonnet-5-5","source":"user"}"#,
        ),
    ];

    for (observation, _) in &cases {
        let inserted = db
            .insert_agent_observation(observation.clone())
            .await
            .expect("insert agent observation");
        assert_eq!(inserted, 1);
    }

    let rows = stored_rows(&db).await;
    assert_eq!(rows.len(), cases.len());
    for (
        (observation_id, session_id, agent_id, harness, observed_at_ms, payload),
        (expected, expected_json),
    ) in rows.iter().zip(&cases)
    {
        assert!(
            uuid::Uuid::parse_str(observation_id).is_ok(),
            "{observation_id}"
        );
        assert_eq!(session_id, &expected.session_id);
        assert_eq!(agent_id, &expected.agent_id);
        assert_eq!(harness, expected.harness);
        assert_eq!(*observed_at_ms, expected.observed_at_ms);
        assert_eq!(payload, expected_json);
        let decoded: AgentObservationPayload =
            serde_json::from_str(payload).expect("decode stored payload");
        assert_eq!(decoded, expected.payload);
    }

    let mut observation_ids: Vec<&String> = rows.iter().map(|row| &row.0).collect();
    observation_ids.sort();
    observation_ids.dedup();
    assert_eq!(observation_ids.len(), cases.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_observation_insert_rejects_negative_observation_time() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = fresh_db(&dir).await;

    let result = db
        .insert_agent_observation(AgentObservation {
            session_id: String::from("cc_session-a"),
            agent_id: None,
            harness: "claude",
            observed_at_ms: -1,
            payload: AgentObservationPayload::ClaudeSessionStart {
                model_id: None,
                source: String::from("startup"),
            },
        })
        .await;

    assert!(result.is_err());
    assert!(stored_rows(&db).await.is_empty());
}
