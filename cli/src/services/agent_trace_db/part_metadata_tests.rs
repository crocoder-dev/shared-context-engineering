use std::path::{Path, PathBuf};

use super::repository::RepositoryAgentTraceDb;
use super::transaction_tests::{message, part};
use super::{InsertPartInsert, PartType, ToolCallId};
use crate::generated_migrations::AGENT_TRACE_REPOSITORY_MIGRATIONS;
use crate::services::db::{DatabaseKind, DbSpec, TursoDb};

const PART_METADATA_MIGRATION: &str = "010_part_metadata";

struct Pre010RepositoryAgentTraceDbSpec;

impl DbSpec for Pre010RepositoryAgentTraceDbSpec {
    fn db_name() -> &'static str {
        "pre-010 repository Agent Trace DB"
    }

    fn db_path() -> anyhow::Result<PathBuf> {
        anyhow::bail!("pre-010 fixture uses explicit paths")
    }

    fn migrations() -> &'static [(&'static str, &'static str)] {
        let position = AGENT_TRACE_REPOSITORY_MIGRATIONS
            .iter()
            .position(|(id, _)| *id == PART_METADATA_MIGRATION)
            .expect("010_part_metadata is embedded");
        &AGENT_TRACE_REPOSITORY_MIGRATIONS[..position]
    }

    const KIND: DatabaseKind = DatabaseKind::AgentTrace;
}

async fn applied_migrations(db: &RepositoryAgentTraceDb) -> Vec<String> {
    db.query_map("SELECT id FROM __sce_migrations ORDER BY id", (), |row| {
        row.get::<String>(0).map_err(Into::into)
    })
    .await
    .expect("migration ledger")
}

async fn create_pre_010_db(path: &Path) {
    let db = TursoDb::<Pre010RepositoryAgentTraceDbSpec>::new_at(path)
        .await
        .expect("pre-010 database");
    db.execute(
        "INSERT INTO parts (id, type, text, message_id, session_id, generated_at_unix_ms, created_at, updated_at)
         VALUES (23, 'text', 'historical', 'cc:subagent:a:b', 'cc_session', 5, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
        (),
    )
    .await
    .expect("seed historical part");
}

#[tokio::test(flavor = "multi_thread")]
async fn part_metadata_migration_upgrades_a_009_database_without_touching_rows() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("agent-trace.db");
    create_pre_010_db(&path).await;

    let db = RepositoryAgentTraceDb::new_at(&path)
        .await
        .expect("upgraded database");

    assert!(applied_migrations(&db)
        .await
        .iter()
        .any(|id| id == PART_METADATA_MIGRATION));
    let rows = db
        .query_map(
            "SELECT id, type || '|' || text || '|' || message_id || '|' || session_id || '|' || created_at || '|' || updated_at,
                    generated_at_unix_ms, tool_call_id, agent_id, agent_type
             FROM parts",
            (),
            |row| {
                Ok((
                    row.get::<i64>(0)?,
                    row.get::<String>(1)?,
                    row.get::<i64>(2)?,
                    row.get::<Option<String>>(3)?,
                    row.get::<Option<String>>(4)?,
                    row.get::<Option<String>>(5)?,
                ))
            },
        )
        .await
        .expect("read parts");
    assert_eq!(
        rows,
        [(
            23,
            String::from("text|historical|cc:subagent:a:b|cc_session|2026-01-01T00:00:00.000Z|2026-01-01T00:00:00.000Z"),
            5,
            None,
            None,
            None,
        )]
    );
}

fn part_with_metadata(
    id: &str,
    tool_call_id: Option<&str>,
    agent: Option<(&str, &str)>,
) -> InsertPartInsert {
    InsertPartInsert {
        part_type: PartType::ToolCall,
        tool_call_id: tool_call_id.map(ToolCallId::new),
        agent_id: agent.map(|(agent_id, _)| agent_id.to_owned()),
        agent_type: agent.map(|(_, agent_type)| agent_type.to_owned()),
        ..part(id)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn part_metadata_persists_through_conversation_and_batch_inserts() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = RepositoryAgentTraceDb::new_at(dir.path().join("agent-trace.db"))
        .await
        .expect("database");

    db.insert_conversation_event(
        message("m-event"),
        part_with_metadata("m-event", Some("toolu_1"), Some(("agent-7", "Explore"))),
    )
    .await
    .expect("conversation event");
    db.insert_parts(vec![
        part_with_metadata("m-batch-1", Some("toolu_1"), None),
        part("m-batch-2"),
        part_with_metadata("m-batch-3", None, Some(("agent-8", "Plan"))),
    ])
    .await
    .expect("batch insert");

    let metadata = db
        .query_map(
            "SELECT message_id, tool_call_id, agent_id, agent_type FROM parts ORDER BY id",
            (),
            |row| {
                Ok((
                    row.get::<String>(0)?,
                    row.get::<Option<String>>(1)?,
                    row.get::<Option<String>>(2)?,
                    row.get::<Option<String>>(3)?,
                ))
            },
        )
        .await
        .expect("read parts");
    let owned = |value: &str| Some(value.to_owned());
    assert_eq!(
        metadata,
        [
            (
                String::from("m-event"),
                owned("toolu_1"),
                owned("agent-7"),
                owned("Explore")
            ),
            (String::from("m-batch-1"), owned("toolu_1"), None, None),
            (String::from("m-batch-2"), None, None, None),
            (
                String::from("m-batch-3"),
                None,
                owned("agent-8"),
                owned("Plan")
            ),
        ]
    );
}
