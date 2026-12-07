use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::services::agent_trace_db::{repository::RepositoryAgentTraceDb, MessageRole};

pub const AGENT_TRACE_EXPORT_BATCH_SIZE: usize = 100;

pub const JS_MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub fn validate_cursor(cursor: i64) -> Result<()> {
    if cursor < 0 {
        bail!("agent trace export cursor must be >= 0, got {cursor}");
    }

    Ok(())
}

pub fn validate_limit(limit: usize) -> Result<()> {
    if limit == 0 {
        bail!("agent trace export limit must be greater than 0");
    }

    if limit > AGENT_TRACE_EXPORT_BATCH_SIZE {
        bail!(
            "agent trace export limit {limit} exceeds maximum batch size {AGENT_TRACE_EXPORT_BATCH_SIZE}"
        );
    }

    Ok(())
}

pub fn validate_js_safe_integer(value: i64) -> Result<()> {
    if !(0..=JS_MAX_SAFE_INTEGER).contains(&value) {
        bail!("agent trace export value {value} is outside the JS-safe-integer range 0..={JS_MAX_SAFE_INTEGER}");
    }

    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTraceMessageExportRow {
    pub source_row_id: i64,
    pub session_id: String,
    pub message_id: String,
    pub role: MessageRole,
    pub generated_at_unix_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTracePartExportRow {
    pub source_row_id: i64,
    pub session_id: String,
    pub message_id: String,
    #[serde(rename = "type")]
    pub part_type: String,
    pub text: String,
    pub generated_at_unix_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTraceAgentTraceExportRow {
    pub source_row_id: i64,
    pub agent_trace_id: String,
    pub commit_id: String,
    pub commit_time_ms: i64,
    pub trace_json: String,
    pub url: String,
    pub remote_url: Option<String>,
    pub commit_patch_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTraceAgentObservationExportRow {
    pub source_row_id: i64,
    pub observation_id: String,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub harness: String,
    pub observed_at_ms: i64,
    pub payload: String,
}

const SELECT_MESSAGES_AFTER_SQL: &str =
    "SELECT id, session_id, message_id, role, generated_at_unix_ms
FROM messages
WHERE id > ?1
ORDER BY id ASC
LIMIT ?2";

const SELECT_PARTS_AFTER_SQL: &str =
    "SELECT id, session_id, message_id, type, text, generated_at_unix_ms
FROM parts
WHERE id > ?1
ORDER BY id ASC
LIMIT ?2";

const SELECT_AGENT_TRACES_AFTER_SQL: &str =
    "SELECT id, agent_trace_id, commit_id, commit_time_ms, trace_json, url, remote_url, commit_patch_id
FROM agent_traces
WHERE id > ?1
ORDER BY id ASC
LIMIT ?2";

const SELECT_AGENT_OBSERVATIONS_AFTER_SQL: &str =
    "SELECT id, observation_id, session_id, agent_id, harness, observed_at_ms, payload
FROM agent_observations
WHERE id > ?1
ORDER BY id ASC
LIMIT ?2";

pub struct AgentTraceExportReader<'a> {
    db: &'a RepositoryAgentTraceDb,
}

impl<'a> AgentTraceExportReader<'a> {
    pub fn new(db: &'a RepositoryAgentTraceDb) -> Self {
        Self { db }
    }

    pub async fn read_messages_after(
        &self,
        cursor: i64,
        limit: usize,
    ) -> Result<Vec<AgentTraceMessageExportRow>> {
        validate_cursor(cursor)?;
        validate_limit(limit)?;

        let rows = self
            .db
            .query_map(
                SELECT_MESSAGES_AFTER_SQL,
                (cursor, limit_as_i64(limit)),
                message_export_row_from_turso,
            )
            .await?;

        for row in &rows {
            validate_js_safe_integer(row.source_row_id)?;
            validate_js_safe_integer(row.generated_at_unix_ms)?;
        }

        Ok(rows)
    }

    pub async fn read_parts_after(
        &self,
        cursor: i64,
        limit: usize,
    ) -> Result<Vec<AgentTracePartExportRow>> {
        validate_cursor(cursor)?;
        validate_limit(limit)?;

        let rows = self
            .db
            .query_map(
                SELECT_PARTS_AFTER_SQL,
                (cursor, limit_as_i64(limit)),
                part_export_row_from_turso,
            )
            .await?;

        for row in &rows {
            validate_js_safe_integer(row.source_row_id)?;
            validate_js_safe_integer(row.generated_at_unix_ms)?;
        }

        Ok(rows)
    }

    pub async fn read_agent_traces_after(
        &self,
        cursor: i64,
        limit: usize,
    ) -> Result<Vec<AgentTraceAgentTraceExportRow>> {
        validate_cursor(cursor)?;
        validate_limit(limit)?;

        let rows = self
            .db
            .query_map(
                SELECT_AGENT_TRACES_AFTER_SQL,
                (cursor, limit_as_i64(limit)),
                agent_trace_export_row_from_turso,
            )
            .await?;

        for row in &rows {
            validate_js_safe_integer(row.source_row_id)?;
            validate_js_safe_integer(row.commit_time_ms)?;
        }

        Ok(rows)
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "consumed once sce sync uploads the agent_observations stream"
        )
    )]
    pub async fn read_agent_observations_after(
        &self,
        cursor: i64,
        limit: usize,
    ) -> Result<Vec<AgentTraceAgentObservationExportRow>> {
        validate_cursor(cursor)?;
        validate_limit(limit)?;

        let rows = self
            .db
            .query_map(
                SELECT_AGENT_OBSERVATIONS_AFTER_SQL,
                (cursor, limit_as_i64(limit)),
                agent_observation_export_row_from_turso,
            )
            .await?;

        for row in &rows {
            validate_js_safe_integer(row.source_row_id)?;
            validate_js_safe_integer(row.observed_at_ms)?;
        }

        Ok(rows)
    }
}

fn message_export_row_from_turso(row: &turso::Row) -> Result<AgentTraceMessageExportRow> {
    Ok(AgentTraceMessageExportRow {
        source_row_id: row.get(0).context("failed to read messages.id")?,
        session_id: row.get(1).context("failed to read messages.session_id")?,
        message_id: row.get(2).context("failed to read messages.message_id")?,
        role: message_role_from_column(
            row.get::<String>(3)
                .context("failed to read messages.role")?
                .as_str(),
        )?,
        generated_at_unix_ms: row
            .get(4)
            .context("failed to read messages.generated_at_unix_ms")?,
    })
}

fn part_export_row_from_turso(row: &turso::Row) -> Result<AgentTracePartExportRow> {
    Ok(AgentTracePartExportRow {
        source_row_id: row.get(0).context("failed to read parts.id")?,
        session_id: row.get(1).context("failed to read parts.session_id")?,
        message_id: row.get(2).context("failed to read parts.message_id")?,
        part_type: row.get(3).context("failed to read parts.type")?,
        text: row.get(4).context("failed to read parts.text")?,
        generated_at_unix_ms: row
            .get(5)
            .context("failed to read parts.generated_at_unix_ms")?,
    })
}

fn agent_trace_export_row_from_turso(row: &turso::Row) -> Result<AgentTraceAgentTraceExportRow> {
    Ok(AgentTraceAgentTraceExportRow {
        source_row_id: row.get(0).context("failed to read agent_traces.id")?,
        agent_trace_id: row
            .get(1)
            .context("failed to read agent_traces.agent_trace_id")?,
        commit_id: row
            .get(2)
            .context("failed to read agent_traces.commit_id")?,
        commit_time_ms: row
            .get(3)
            .context("failed to read agent_traces.commit_time_ms")?,
        trace_json: row
            .get(4)
            .context("failed to read agent_traces.trace_json")?,
        url: row.get(5).context("failed to read agent_traces.url")?,
        remote_url: row
            .get(6)
            .context("failed to read agent_traces.remote_url")?,
        commit_patch_id: row
            .get(7)
            .context("failed to read agent_traces.commit_patch_id")?,
    })
}

fn agent_observation_export_row_from_turso(
    row: &turso::Row,
) -> Result<AgentTraceAgentObservationExportRow> {
    Ok(AgentTraceAgentObservationExportRow {
        source_row_id: row.get(0).context("failed to read agent_observations.id")?,
        observation_id: row
            .get(1)
            .context("failed to read agent_observations.observation_id")?,
        session_id: row
            .get(2)
            .context("failed to read agent_observations.session_id")?,
        agent_id: row
            .get(3)
            .context("failed to read agent_observations.agent_id")?,
        harness: row
            .get(4)
            .context("failed to read agent_observations.harness")?,
        observed_at_ms: row
            .get(5)
            .context("failed to read agent_observations.observed_at_ms")?,
        payload: row
            .get(6)
            .context("failed to read agent_observations.payload")?,
    })
}

fn message_role_from_column(value: &str) -> Result<MessageRole> {
    match value {
        "user" => Ok(MessageRole::User),
        "assistant" => Ok(MessageRole::Assistant),
        other => bail!("agent trace export encountered unknown messages.role value: {other}"),
    }
}

fn limit_as_i64(limit: usize) -> i64 {
    i64::try_from(limit).expect("validated limit should fit in i64")
}

#[cfg(test)]
mod tests {
    use super::{AgentTraceAgentObservationExportRow, AgentTraceExportReader};
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::agent_trace_db::transaction_tests::open;
    use crate::services::agent_trace_db::AgentTraceInsert;

    const RAW_TRACE_JSON: &str = "{\"b\": 1,\n  \"a\":2 }";
    const PATCH_ID: &str = "0123456789abcdef0123456789abcdef01234567";

    #[tokio::test]
    async fn read_agent_traces_after_exports_commit_patch_id_with_raw_trace_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        for (commit_id, commit_patch_id) in [("with", Some(PATCH_ID)), ("without", None)] {
            db.insert_agent_trace(AgentTraceInsert {
                commit_id,
                commit_time_ms: 1,
                trace_json: RAW_TRACE_JSON,
                agent_trace_id: commit_id,
                url: "https://example.test/trace",
                remote_url: "https://example.test/repo.git",
                commit_patch_id,
            })
            .await
            .expect("insert agent trace");
        }

        let rows = AgentTraceExportReader::new(&db)
            .read_agent_traces_after(0, 100)
            .await
            .expect("read agent traces");

        let ids: Vec<i64> = rows.iter().map(|row| row.source_row_id).collect();
        assert_eq!(ids, [1, 2]);
        assert_eq!(rows[0].commit_patch_id.as_deref(), Some(PATCH_ID));
        assert_eq!(rows[1].commit_patch_id, None);
        assert!(rows.iter().all(|row| row.trace_json == RAW_TRACE_JSON));

        let serialized: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| serde_json::to_value(row).expect("serialize row"))
            .collect();
        assert_eq!(serialized[0]["commitPatchId"], PATCH_ID);
        assert!(serialized[1]
            .as_object()
            .expect("row object")
            .get("commitPatchId")
            .is_some_and(serde_json::Value::is_null));
        assert!(serialized
            .iter()
            .all(|row| row["traceJson"] == RAW_TRACE_JSON
                && row["commitId"].is_string()
                && row["sourceRowId"].is_i64()
                && row["remoteUrl"] == "https://example.test/repo.git"));
    }

    const RAW_OBSERVATION_PAYLOAD: &str = "{ \"z\":1,\n\t\"type\" : \"claude_session_start\"}";

    async fn insert_observation(db: &RepositoryAgentTraceDb, id: i64, agent_id: Option<&str>) {
        db.execute(
            "INSERT INTO agent_observations
             (id, observation_id, session_id, agent_id, harness, observed_at_ms, payload)
             VALUES (?1, ?2, 'cc_session-a', ?3, 'claude', ?4, ?5)",
            (
                id,
                format!("obs-{id}"),
                agent_id,
                1_000 + id,
                RAW_OBSERVATION_PAYLOAD,
            ),
        )
        .await
        .expect("insert agent observation");
    }

    fn source_row_ids(rows: &[AgentTraceAgentObservationExportRow]) -> Vec<i64> {
        rows.iter().map(|row| row.source_row_id).collect()
    }

    #[tokio::test]
    async fn read_agent_observations_after_exports_raw_payload_with_exact_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        insert_observation(&db, 1, None).await;
        insert_observation(&db, 2, Some("agent-9")).await;

        let rows = AgentTraceExportReader::new(&db)
            .read_agent_observations_after(0, 100)
            .await
            .expect("read agent observations");

        assert_eq!(source_row_ids(&rows), [1, 2]);
        assert_eq!(rows[1].agent_id.as_deref(), Some("agent-9"));

        let main_agent = serde_json::to_value(&rows[0]).expect("serialize row");
        let main_agent = main_agent.as_object().expect("row object");
        let mut keys: Vec<&str> = main_agent.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "agentId",
                "harness",
                "observationId",
                "observedAtMs",
                "payload",
                "sessionId",
                "sourceRowId",
            ]
        );
        assert!(main_agent["agentId"].is_null());
        assert_eq!(main_agent["sourceRowId"], 1);
        assert_eq!(main_agent["observationId"], "obs-1");
        assert_eq!(main_agent["sessionId"], "cc_session-a");
        assert_eq!(main_agent["harness"], "claude");
        assert_eq!(main_agent["observedAtMs"], 1_001);
        assert_eq!(
            main_agent["payload"].as_str().map(str::as_bytes),
            Some(RAW_OBSERVATION_PAYLOAD.as_bytes())
        );
    }

    #[tokio::test]
    async fn read_agent_observations_after_pages_by_cursor_and_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        for id in [3, 5, 8, 13, 21] {
            insert_observation(&db, id, None).await;
        }
        let reader = AgentTraceExportReader::new(&db);

        let first = reader
            .read_agent_observations_after(4, 2)
            .await
            .expect("first page");
        assert_eq!(source_row_ids(&first), [5, 8]);

        let second = reader
            .read_agent_observations_after(8, 2)
            .await
            .expect("second page");
        assert_eq!(source_row_ids(&second), [13, 21]);

        let after_last = reader
            .read_agent_observations_after(21, 2)
            .await
            .expect("page after last row");
        assert!(after_last.is_empty());

        assert!(reader.read_agent_observations_after(-1, 2).await.is_err());
        assert!(reader.read_agent_observations_after(0, 0).await.is_err());
    }
}
