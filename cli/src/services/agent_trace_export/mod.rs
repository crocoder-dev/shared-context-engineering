use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::services::agent_trace_db::{
    repository::RepositoryAgentTraceDb, AgentObservationPayload, MessageRole, PartType,
    LOCAL_MESSAGE_ID_PREFIX, LOCAL_OBSERVATION_ID_PREFIX, SUBAGENT_RESPONSE_MESSAGE_ID_PREFIX,
};
use crate::services::hooks::claude_transforms::remote_prompt_expansion_part_text;
use crate::services::hooks::tool_call_part::remote_tool_call_part_text;
use crate::services::observability::traits::Logger;
use remote_bounds::{capture_text, is_remote_id, LONG_BOUND_BYTES};

pub const AGENT_TRACE_EXPORT_BATCH_SIZE: usize = 100;

const PAYLOAD_READ_PAGE_SIZE: usize = 8;

#[cfg(test)]
pub(crate) mod control_plane_contract;

pub(crate) mod remote_bounds;

const EXPORT_ROW_WITHHELD_EVENT: &str = "sce.sync.export_row_withheld";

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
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
WHERE id > ?1 AND substr(message_id, 1, length(?3)) <> ?3
ORDER BY id ASC
LIMIT ?2";

const SELECT_PARTS_AFTER_SQL: &str =
    "SELECT id, session_id, message_id, type, text, generated_at_unix_ms, tool_call_id, agent_id, agent_type
FROM parts
WHERE id > ?1
  AND substr(message_id, 1, length(?3)) <> ?3
  AND type IN ('text', 'reasoning', 'patch', 'question', 'mcp_tool', 'tool_failure', 'turn_failure', 'tool_call', 'tool_result', 'prompt_expansion')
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
WHERE id > ?1 AND substr(observation_id, 1, length(?3)) <> ?3
ORDER BY id ASC
LIMIT ?2";

pub struct AgentTraceExportReader<'a, L> {
    db: &'a RepositoryAgentTraceDb,
    logger: &'a L,
}

impl<'a, L: Logger> AgentTraceExportReader<'a, L> {
    pub fn new(db: &'a RepositoryAgentTraceDb, logger: &'a L) -> Self {
        Self { db, logger }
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
                (cursor, limit_as_i64(limit), LOCAL_MESSAGE_ID_PREFIX),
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
            .read_projected_after(
                cursor,
                limit,
                PAYLOAD_READ_PAGE_SIZE,
                async |cursor, page_size| {
                    self.db
                        .query_map(
                            SELECT_PARTS_AFTER_SQL,
                            (cursor, limit_as_i64(page_size), LOCAL_MESSAGE_ID_PREFIX),
                            part_export_row_from_turso,
                        )
                        .await
                },
                |row| row.source_row_id,
                remote_part_row,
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

    pub async fn read_agent_observations_after(
        &self,
        cursor: i64,
        limit: usize,
    ) -> Result<Vec<AgentTraceAgentObservationExportRow>> {
        validate_cursor(cursor)?;
        validate_limit(limit)?;

        let rows = self
            .read_projected_after(
                cursor,
                limit,
                PAYLOAD_READ_PAGE_SIZE,
                async |cursor, page_size| {
                    self.db
                        .query_map(
                            SELECT_AGENT_OBSERVATIONS_AFTER_SQL,
                            (cursor, limit_as_i64(page_size), LOCAL_OBSERVATION_ID_PREFIX),
                            agent_observation_export_row_from_turso,
                        )
                        .await
                },
                |row| row.source_row_id,
                remote_observation_row,
            )
            .await?;

        for row in &rows {
            validate_js_safe_integer(row.source_row_id)?;
            validate_js_safe_integer(row.observed_at_ms)?;
        }

        Ok(rows)
    }

    async fn read_projected_after<T>(
        &self,
        mut cursor: i64,
        limit: usize,
        page_size: usize,
        read_page: impl AsyncFn(i64, usize) -> Result<Vec<T>>,
        source_row_id: impl Fn(&T) -> i64,
        project: impl Fn(T) -> Option<T>,
    ) -> Result<Vec<T>> {
        let mut exportable = Vec::new();
        loop {
            let requested = page_size.min(limit - exportable.len());
            let page = read_page(cursor, requested).await?;
            let page_len = page.len();
            for row in page {
                cursor = source_row_id(&row);
                match project(row) {
                    Some(row) => exportable.push(row),
                    None => self.logger.warn(
                        EXPORT_ROW_WITHHELD_EVENT,
                        "Withheld a local row that cannot be projected for upload.",
                        &[("source_row_id", &cursor.to_string())],
                        None,
                    ),
                }
            }
            if exportable.len() == limit || page_len < requested {
                return Ok(exportable);
            }
        }
    }
}

fn remote_part_row(mut row: AgentTracePartExportRow) -> Option<AgentTracePartExportRow> {
    let is_subagent_response = row.agent_id.as_deref().is_some_and(|id| !id.is_empty())
        || row
            .message_id
            .starts_with(SUBAGENT_RESPONSE_MESSAGE_ID_PREFIX);
    for metadata in [
        &mut row.tool_call_id,
        &mut row.agent_id,
        &mut row.agent_type,
    ] {
        *metadata = metadata.take().filter(|value| is_remote_id(value));
    }
    if row.part_type == PartType::PromptExpansion.to_string() {
        row.text = remote_prompt_expansion_part_text(&row.text)?;
        return Some(row);
    }
    if row.part_type == PartType::Text.to_string() && is_subagent_response {
        row.text = capture_text(&row.text, LONG_BOUND_BYTES).value;
        return Some(row);
    }
    let tool_part_type = [
        PartType::ToolCall,
        PartType::ToolResult,
        PartType::McpTool,
        PartType::ToolFailure,
    ]
    .into_iter()
    .find(|part_type| part_type.to_string() == row.part_type);
    if let Some(part_type) = tool_part_type {
        row.text = remote_tool_call_part_text(part_type, &row.text)?;
    }
    Some(row)
}

fn remote_observation_row(
    mut row: AgentTraceAgentObservationExportRow,
) -> Option<AgentTraceAgentObservationExportRow> {
    let stored: Value = serde_json::from_str(&row.payload).ok()?;
    let payload = AgentObservationPayload::deserialize(&stored).ok()?;
    if serde_json::to_value(&payload).ok()? != stored {
        return None;
    }
    row.payload = serde_json::to_string(&payload.to_remote()?).ok()?;
    Some(row)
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
        tool_call_id: row.get(6).context("failed to read parts.tool_call_id")?,
        agent_id: row.get(7).context("failed to read parts.agent_id")?,
        agent_type: row.get(8).context("failed to read parts.agent_type")?,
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
    use crate::services::observability::traits::NoopLogger;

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

        let rows = AgentTraceExportReader::new(&db, &NoopLogger)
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

    const RAW_OBSERVATION_PAYLOAD: &str =
        "{ \"source\":\"startup\",\n\t\"type\" : \"claude_session_start\"}";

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
    async fn read_agent_observations_after_reserializes_payload_with_exact_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        insert_observation(&db, 1, None).await;
        insert_observation(&db, 2, Some("agent-9")).await;

        let rows = AgentTraceExportReader::new(&db, &NoopLogger)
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
            main_agent["payload"].as_str(),
            Some(r#"{"type":"claude_session_start","source":"startup"}"#)
        );
    }

    #[tokio::test]
    async fn read_agent_observations_after_pages_by_cursor_and_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        for id in [3, 5, 8, 13, 21] {
            insert_observation(&db, id, None).await;
        }
        let reader = AgentTraceExportReader::new(&db, &NoopLogger);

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

#[cfg(test)]
mod local_only_export {
    use serde_json::{json, Value};

    use std::cell::RefCell;

    use super::{AgentTraceExportReader, PAYLOAD_READ_PAGE_SIZE};
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::agent_trace_db::transaction_tests::{message, open, part};
    use crate::services::agent_trace_db::{
        AgentObservation, AgentObservationPayload, ClaudeModelSwitchLocal,
        ClaudeModelUsageCounters, ClaudeModelUsageSnapshot, ClaudePermissionDeniedLocal,
        ClaudePermissionRequestLocal, ClaudeSessionStartLocal, ClaudeSubagentStopLocal,
    };
    use crate::services::observability::traits::NoopLogger;

    async fn insert_part(
        db: &RepositoryAgentTraceDb,
        message_id: &str,
        part_type: &str,
        text: &str,
    ) {
        db.execute(
            "INSERT INTO parts (type, text, message_id, session_id, generated_at_unix_ms)
             VALUES (?1, ?2, ?3, 'session', 1)",
            (part_type, text, message_id),
        )
        .await
        .expect("insert part");
    }

    async fn insert_observation(db: &RepositoryAgentTraceDb, observation_id: &str, payload: &str) {
        db.execute(
            "INSERT INTO agent_observations
             (observation_id, session_id, agent_id, harness, observed_at_ms, payload)
             VALUES (?1, 'cc_session-a', NULL, 'claude', 1, ?2)",
            (observation_id, payload),
        )
        .await
        .expect("insert observation");
    }

    async fn exported_part_texts(db: &RepositoryAgentTraceDb) -> Vec<String> {
        AgentTraceExportReader::new(db, &NoopLogger)
            .read_parts_after(0, 100)
            .await
            .expect("read parts")
            .into_iter()
            .map(|row| row.text)
            .collect()
    }

    fn tool_part(input: &Value, outcome: &str) -> String {
        format!(
            r#"{{"tool_use_id":"t","tool_name":"mcp__a__b","input":{input},"input_truncated":false,"input_original_bytes":9,{outcome},"truncated":false,"original_bytes":4}}"#
        )
    }

    #[tokio::test]
    async fn current_tool_parts_export_byte_identical_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let success = tool_part(
            &json!({"a": 0.1, "b": 985.699_999_999_999_9, "c": [null, 18_446_744_073_709_551_615_u64]}),
            r#""status":"success","response":{"ok":true}"#,
        );
        let error = tool_part(&json!(null), r#""status":"error","error":"boom""#);
        let interrupted = tool_part(
            &json!("x"),
            r#""status":"error","error":"stop","is_interrupt":true"#,
        );
        insert_part(&db, "cc:mcp:a", "mcp_tool", &success).await;
        insert_part(&db, "cc:tool:b", "tool_failure", &error).await;
        insert_part(&db, "cc:tool:c", "tool_failure", &interrupted).await;

        assert_eq!(
            exported_part_texts(&db).await,
            [success, error, interrupted]
        );
    }

    #[tokio::test]
    async fn oversized_tool_parts_are_bounded_to_16_kib_on_export() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let large = "a".repeat(20 * 1024);
        let stored = tool_part(
            &json!(large),
            &format!(
                r#""status":"success","response":{},"agent_id":"secret""#,
                json!({"blob": large})
            ),
        );
        insert_part(&db, "cc:mcp:a", "mcp_tool", &stored).await;

        let exported: Value =
            serde_json::from_str(&exported_part_texts(&db).await[0]).expect("part JSON");

        assert_eq!(exported["input"], "a".repeat(16 * 1024 - 2));
        assert_eq!(exported["input_truncated"], true);
        assert_eq!(exported["input_original_bytes"], 9);
        let response = exported["response"].as_str().expect("response prefix");
        assert!(response.starts_with(r#"{"blob":"aaa"#));
        assert!(json!(response).to_string().len() <= 16 * 1024);
        assert_eq!(exported["truncated"], true);
        assert_eq!(exported["original_bytes"], 4);
        assert_eq!(exported["agent_id"], "secret");
    }

    #[tokio::test]
    async fn local_only_and_unprojectable_parts_and_messages_are_withheld() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut db = open(&dir.path().join("agent-trace.db")).await;
        for id in ["cc:local:result:t", "cc:localish", "m"] {
            db.insert_conversation_event(message(id), part(id))
                .await
                .expect("insert event");
        }
        let unknown_field = tool_part(
            &json!(1),
            r#""status":"success","response":1,"future_field":"secret""#,
        );
        let unknown_status = tool_part(&json!(1), r#""status":"requested""#);
        insert_part(&db, "m2", "mcp_tool", &unknown_field).await;
        insert_part(&db, "m3", "tool_failure", &unknown_status).await;
        insert_part(&db, "m4", "mcp_tool", "not json").await;
        insert_part(&db, "m5", "tool_result", "secret").await;
        insert_part(&db, "m6", "turn_failure", "kept").await;
        insert_part(&db, "cc:local:attempt:t", "text", "secret").await;

        let reader = AgentTraceExportReader::new(&db, &NoopLogger);
        let messages = reader.read_messages_after(0, 100).await.expect("messages");
        let message_ids: Vec<&str> = messages.iter().map(|row| row.message_id.as_str()).collect();
        assert_eq!(message_ids, ["cc:localish", "m"]);

        let mut cursor = 0;
        let mut texts = Vec::new();
        while let Some(row) = reader
            .read_parts_after(cursor, 1)
            .await
            .expect("parts")
            .pop()
        {
            cursor = row.source_row_id;
            texts.push((row.message_id, row.text));
        }
        let expected = [("cc:localish", "text"), ("m", "text"), ("m6", "kept")]
            .map(|(id, text)| (id.to_string(), text.to_string()));
        assert_eq!(texts, expected);
    }

    #[tokio::test]
    async fn tool_call_and_tool_result_parts_export_only_outside_the_local_namespace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let requested = tool_part(
            &json!(1),
            r#""status":"requested","permission_mode":"default""#,
        );
        let delivered = tool_part(
            &json!(1),
            r#""status":"delivered","response":"ok","batch_index":0"#,
        );
        let success = tool_part(
            &json!(1),
            r#""status":"success","response":"ok","agent_id":"a1""#,
        );
        for (prefix, text, part_type) in [
            ("cc:local:attempt:t", &requested, "tool_call"),
            ("cc:local:batch:t", &delivered, "tool_result"),
            ("cc:local:result:t", &success, "tool_result"),
            ("cc:attempt:t", &requested, "tool_call"),
            ("cc:batch:t", &delivered, "tool_result"),
            ("cc:result:t", &success, "tool_result"),
        ] {
            insert_part(&db, prefix, part_type, text).await;
        }
        insert_part(&db, "cc:result:u", "tool_result", &requested).await;

        let rows = AgentTraceExportReader::new(&db, &NoopLogger)
            .read_parts_after(0, 100)
            .await
            .expect("parts");

        let parsed = |text: &str| serde_json::from_str::<Value>(text).expect("part JSON");
        let exported: Vec<(&str, Value)> = rows
            .iter()
            .map(|row| (row.message_id.as_str(), parsed(&row.text)))
            .collect();
        assert_eq!(
            exported,
            [
                ("cc:attempt:t", parsed(&requested)),
                ("cc:batch:t", parsed(&delivered)),
                ("cc:result:t", parsed(&success)),
            ]
        );
    }

    #[tokio::test]
    async fn prompt_expansion_parts_export_projected_only_outside_the_local_namespace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let stored = r#"{"expansion_type":"skill","command_name":"sce-plan","command_args":null,"command_source":null,"prompt":"/sce-plan","prompt_id":null}"#;
        insert_part(&db, "cc:local:expansion:a", "prompt_expansion", stored).await;
        insert_part(&db, "cc:expansion:b", "prompt_expansion", stored).await;
        insert_part(&db, "cc:expansion:c", "prompt_expansion", "secret").await;

        let rows = AgentTraceExportReader::new(&db, &NoopLogger)
            .read_parts_after(0, 100)
            .await
            .expect("parts");
        let exported: Vec<(&str, Value)> = rows
            .iter()
            .map(|row| {
                let text = serde_json::from_str(&row.text).expect("part JSON");
                (row.message_id.as_str(), text)
            })
            .collect();
        assert_eq!(
            exported,
            [(
                "cc:expansion:b",
                json!({"expansion_type": "skill", "command_name": "sce-plan", "prompt": "/sce-plan"})
            )]
        );
    }

    #[tokio::test]
    async fn every_existing_observation_variant_exports_byte_identical_payloads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let text = |value: &str| value.to_string();
        let payloads = [
            AgentObservationPayload::ClaudeSessionStart {
                model_id: Some(text("m")),
                source: text("startup"),
                local: ClaudeSessionStartLocal::default(),
            },
            AgentObservationPayload::ClaudeSessionStart {
                model_id: None,
                source: text("resume"),
                local: ClaudeSessionStartLocal::default(),
            },
            AgentObservationPayload::ClaudeModelSwitch {
                from_model: text("a"),
                to_model: text("b"),
                source: text("user"),
                local: ClaudeModelSwitchLocal::default(),
            },
            AgentObservationPayload::ClaudeSessionEnd {
                reason: text("exit"),
                prompt_id: None,
            },
            AgentObservationPayload::ClaudePreCompact {
                trigger: text("auto"),
                custom_instructions: None,
                prompt_id: None,
            },
            AgentObservationPayload::ClaudePostCompact {
                trigger: text("manual"),
                compact_summary: None,
                prompt_id: None,
            },
            AgentObservationPayload::ClaudePermissionRequest {
                tool_name: text("Bash"),
                permission_mode: Some(text("plan")),
                local: ClaudePermissionRequestLocal::default(),
            },
            AgentObservationPayload::ClaudePermissionDenied {
                tool_name: text("Bash"),
                tool_use_id: text("t"),
                reason: text("no"),
                permission_mode: None,
                local: ClaudePermissionDeniedLocal::default(),
            },
            AgentObservationPayload::ClaudeSubagentStart {
                agent_type: Some(text("Explore")),
                prompt_id: None,
            },
            AgentObservationPayload::ClaudeSubagentStop {
                agent_type: None,
                local: ClaudeSubagentStopLocal::default(),
            },
            AgentObservationPayload::ClaudeModelUsage(ClaudeModelUsageSnapshot {
                message_id: text("msg"),
                request_id: None,
                model_id: Some(text("m")),
                stop_reason: None,
                counters: ClaudeModelUsageCounters {
                    input_tokens: Some(1),
                    ..ClaudeModelUsageCounters::default()
                },
                iterations: Some(vec![ClaudeModelUsageCounters::default()]),
            }),
            AgentObservationPayload::ClaudeModelInvocationTime {
                message_id: text("msg"),
                invocation_at_ms: 7,
            },
        ];
        for payload in &payloads {
            db.insert_agent_observation(AgentObservation {
                session_id: text("cc_s"),
                agent_id: None,
                harness: "claude",
                observed_at_ms: 1,
                payload: payload.clone(),
            })
            .await
            .expect("insert observation");
        }
        let stored: Vec<String> = db
            .query_map(
                "SELECT payload FROM agent_observations ORDER BY id",
                (),
                |row| row.get::<String>(0).map_err(Into::into),
            )
            .await
            .expect("stored payloads");

        let exported: Vec<String> = AgentTraceExportReader::new(&db, &NoopLogger)
            .read_agent_observations_after(0, 100)
            .await
            .expect("observations")
            .into_iter()
            .map(|row| row.payload)
            .collect();

        assert_eq!(exported.len(), payloads.len());
        assert_eq!(exported, stored);
    }

    #[tokio::test]
    async fn local_only_and_unprojectable_observations_are_withheld() {
        const KEPT: &str = r#"{"type":"claude_session_end","reason":"exit"}"#;
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        insert_observation(&db, "local-1", KEPT).await;
        insert_observation(&db, "local-3", r#"{"type":"claude_stop"}"#).await;
        for (id, payload) in [
            ("a", r#"{"type":"claude_setup","trigger":""}"#),
            (
                "b",
                r#"{"type":"claude_session_end","reason":"x","cwd":"/secret"}"#,
            ),
            (
                "c",
                r#"{"type":"claude_model_usage","message_id":"m","iterations":[{"secret":1}]}"#,
            ),
            ("d", r#"{"type":"claude_session_end"}"#),
            ("e", "not json"),
            ("f", r#"{"type":"claude_future_event"}"#),
        ] {
            insert_observation(&db, id, payload).await;
        }
        insert_observation(&db, "kept", KEPT).await;
        insert_observation(&db, "local-2", KEPT).await;
        let reader = AgentTraceExportReader::new(&db, &NoopLogger);

        let rows = reader
            .read_agent_observations_after(0, 2)
            .await
            .expect("observations");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].observation_id, "kept");
        assert_eq!(rows[0].payload, KEPT);
        assert!(reader
            .read_agent_observations_after(rows[0].source_row_id, 2)
            .await
            .expect("trailing rows")
            .is_empty());
    }

    #[tokio::test]
    async fn observation_new_fields_export_through_the_remote_projection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let over_id = "i".repeat(3_073);
        let stored = [
            json!({"type":"claude_session_start","source":"startup","cwd":"/repo","sce_version":"1","claude_path_version":"2","prompt_id":"p","context_tokens":-1}),
            json!({"type":"claude_model_switch","from_model":"a","to_model":"b","source":"user","pricing":"catalog","estimated_cache_write_usd":0.1723,"prompt_id":over_id}),
            json!({"type":"claude_pre_compact","trigger":"manual","custom_instructions":"keep it","prompt_id":"p"}),
            json!({"type":"claude_post_compact","trigger":"manual","compact_summary":"summary","prompt_id":"p"}),
            json!({"type":"claude_permission_request","tool_name":"Bash","tool_input":{"command":"ls"},"permission_suggestions":[{"type":"addRules","secret":1}],"prompt_id":"p"}),
            json!({"type":"claude_permission_denied","tool_name":"Bash","tool_use_id":"t","reason":"no","mcp_server":{"name":"srv","url":"https://secret"},"prompt_id":"p"}),
            json!({"type":"claude_subagent_stop","agent_type":"Explore","agent_transcript_path":"/agent.jsonl","background_tasks":[{"id":"bg","pid":7}],"prompt_id":"p"}),
            json!({"type":"claude_session_end","reason":"other","prompt_id":"p"}),
            json!({"type":"claude_subagent_start","agent_type":"Explore","prompt_id":"p"}),
        ];
        for (index, payload) in stored.iter().enumerate() {
            db.execute(
                "INSERT INTO agent_observations (observation_id, session_id, harness, observed_at_ms, payload) VALUES (?1, 'cc_s', 'claude', 1, ?2)",
                (format!("o{index}"), payload.to_string()),
            )
            .await
            .expect("insert raw observation");
        }

        let exported: Vec<Value> = AgentTraceExportReader::new(&db, &NoopLogger)
            .read_agent_observations_after(0, 100)
            .await
            .expect("observations")
            .into_iter()
            .map(|row| serde_json::from_str(&row.payload).expect("exported JSON"))
            .collect();

        assert_eq!(
            exported,
            [
                json!({"type":"claude_session_start","source":"startup","cwd":"/repo","sce_version":"1","claude_path_version":"2","prompt_id":"p"}),
                json!({"type":"claude_model_switch","from_model":"a","to_model":"b","source":"user","pricing":"catalog","estimated_cache_write_usd":0.1723}),
                stored[2].clone(),
                stored[3].clone(),
                json!({"type":"claude_permission_request","tool_name":"Bash","tool_input":{"command":"ls"},"permission_suggestions":[{"type":"addRules"}],"prompt_id":"p"}),
                json!({"type":"claude_permission_denied","tool_name":"Bash","tool_use_id":"t","reason":"no","mcp_server":{"name":"srv"},"prompt_id":"p"}),
                json!({"type":"claude_subagent_stop","agent_type":"Explore","agent_transcript_path":"/agent.jsonl","background_tasks":[{"id":"bg"}],"prompt_id":"p"}),
                stored[7].clone(),
                stored[8].clone(),
            ]
        );
        for payload in &exported {
            assert_eq!(
                super::control_plane_contract::check_observation_payload(payload),
                [],
                "{payload}"
            );
        }
    }

    #[tokio::test]
    async fn projected_reads_stay_within_the_page_size_and_the_batch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let reader = AgentTraceExportReader::new(&db, &NoopLogger);
        let requests = RefCell::new(Vec::new());

        let rows = reader
            .read_projected_after(
                0,
                20,
                PAYLOAD_READ_PAGE_SIZE,
                async |cursor, size| {
                    requests.borrow_mut().push((cursor, size));
                    Ok((cursor + 1..=40).take(size).collect())
                },
                |row| *row,
                |row| (!(9..=24).contains(&row)).then_some(row),
            )
            .await
            .expect("read");

        assert_eq!(rows, (1..=8).chain(25..=36).collect::<Vec<i64>>());
        assert_eq!(
            requests.into_inner(),
            [(0, 8), (8, 8), (16, 8), (24, 8), (32, 4)]
        );
    }

    async fn insert_numbered_parts(
        db: &RepositoryAgentTraceDb,
        ids: std::ops::RangeInclusive<usize>,
        part_type: &str,
        text: &str,
    ) {
        for id in ids {
            insert_part(db, &format!("m{id}"), part_type, text).await;
        }
    }

    #[tokio::test]
    async fn parts_batches_fill_across_pages_and_advance_past_withheld_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        insert_numbered_parts(&db, 1..=5, "text", "kept").await;
        insert_numbered_parts(&db, 6..=125, "mcp_tool", "not json").await;
        insert_numbered_parts(&db, 126..=235, "text", "kept").await;
        insert_numbered_parts(&db, 236..=250, "mcp_tool", "not json").await;
        let reader = AgentTraceExportReader::new(&db, &NoopLogger);

        let mut cursor = 0;
        let mut batches = Vec::new();
        loop {
            let rows = reader.read_parts_after(cursor, 100).await.expect("parts");
            let Some(last) = rows.last() else { break };
            cursor = last.source_row_id;
            batches.push(rows.iter().map(|row| row.source_row_id).collect::<Vec<_>>());
        }

        assert_eq!(
            batches,
            [
                (1..=5).chain(126..=220).collect::<Vec<i64>>(),
                (221..=235).collect(),
            ]
        );
    }

    #[tokio::test]
    async fn large_tool_parts_are_bounded_and_ordered_across_pages() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let large = json!("a".repeat(1024 * 1024));
        for id in 1..=20 {
            let stored = tool_part(&large, &format!(r#""status":"success","response":{id}"#));
            insert_part(&db, &format!("cc:mcp:{id}"), "mcp_tool", &stored).await;
        }

        let texts = exported_part_texts(&db).await;

        let responses: Vec<Value> = texts
            .iter()
            .map(|text| {
                assert!(text.len() < 17 * 1024, "{}", text.len());
                serde_json::from_str::<Value>(text).expect("part JSON")["response"].clone()
            })
            .collect();
        assert_eq!(responses, (1..=20).map(|id| json!(id)).collect::<Vec<_>>());
    }
}

#[cfg(test)]
mod remote_subagent_response {
    use serde_json::Value;

    use super::AgentTraceExportReader;
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::agent_trace_db::transaction_tests::open;
    use crate::services::agent_trace_export::control_plane_contract::check_part;
    use crate::services::hooks::claude_fixture::claude_fixture;
    use crate::services::observability::traits::NoopLogger;

    const LONG: usize = 16_384;

    async fn insert_part(
        db: &RepositoryAgentTraceDb,
        message_id: &str,
        part_type: &str,
        text: &str,
    ) {
        db.execute(
            "INSERT INTO parts (type, text, message_id, session_id, generated_at_unix_ms)
             VALUES (?1, ?2, ?3, 'cc_session', 1)",
            (part_type, text, message_id),
        )
        .await
        .expect("insert part");
    }

    async fn exported_parts(db: &RepositoryAgentTraceDb) -> Vec<(String, String)> {
        AgentTraceExportReader::new(db, &NoopLogger)
            .read_parts_after(0, 100)
            .await
            .expect("read parts")
            .into_iter()
            .map(|row| (row.message_id, row.text))
            .collect()
    }

    fn encoded(text: &str) -> usize {
        Value::from(text).to_string().len()
    }

    fn subagent_message_id(agent_id: &str, completion: usize) -> String {
        format!("cc:subagent:{agent_id}:0198c0de-0000-7000-8000-{completion:012}")
    }

    #[tokio::test]
    async fn real_fixture_subagent_responses_export_unchanged_and_conform() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let mut expected = Vec::new();
        for (completion, name) in [
            "SubagentStop",
            "SubagentStop-resumed-1",
            "SubagentStop-resumed-2",
            "SubagentStop-resumed-3",
        ]
        .into_iter()
        .enumerate()
        {
            let event = claude_fixture(name);
            let agent_id = event["agent_id"].as_str().expect("agent_id");
            let response = event["last_assistant_message"].as_str().expect("response");
            let message_id = subagent_message_id(agent_id, completion);
            insert_part(&db, &message_id, "text", response).await;
            expected.push((message_id, response.to_owned()));
        }

        let exported = exported_parts(&db).await;
        assert_eq!(exported, expected);
        for (message_id, text) in &exported {
            let violations = check_part("text", message_id, text);
            assert!(violations.is_empty(), "{message_id}: {violations:?}");
        }
    }

    #[tokio::test]
    async fn subagent_responses_are_cut_to_the_bound_and_other_text_is_unchanged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let at_bound = format!("{}€", "a".repeat(LONG - encoded("€")));
        assert_eq!(encoded(&at_bound), LONG);
        let over_bound = format!("{at_bound}b");
        let escaped_cut = format!("{}\"", "a".repeat(LONG - 3));
        assert_eq!(encoded(&escaped_cut), LONG + 1);
        let long_text = "\"".repeat(LONG);

        let rows = [
            (subagent_message_id("agent-1", 1), "text", at_bound.as_str()),
            (
                subagent_message_id("agent-1", 2),
                "text",
                over_bound.as_str(),
            ),
            (
                subagent_message_id("agent-1", 3),
                "text",
                escaped_cut.as_str(),
            ),
            ("cc:local:subagent:agent-1:x".to_owned(), "text", "secret"),
            ("prompt-message".to_owned(), "text", long_text.as_str()),
            ("cc:subagentish".to_owned(), "text", long_text.as_str()),
            (
                subagent_message_id("agent-1", 4),
                "reasoning",
                long_text.as_str(),
            ),
        ];
        for (message_id, part_type, text) in &rows {
            insert_part(&db, message_id, part_type, text).await;
        }

        let exported = exported_parts(&db).await;
        let texts: Vec<&str> = exported.iter().map(|(_, text)| text.as_str()).collect();
        assert_eq!(
            texts,
            [
                at_bound.as_str(),
                at_bound.as_str(),
                &escaped_cut[..LONG - 3],
                long_text.as_str(),
                long_text.as_str(),
                long_text.as_str(),
            ]
        );
        for (message_id, text) in &exported[..3] {
            let violations = check_part("text", message_id, text);
            assert!(violations.is_empty(), "{message_id}: {violations:?}");
        }
    }
}

#[cfg(test)]
mod execution_observation_export {
    use serde_json::{json, Value};

    use super::AgentTraceExportReader;
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::agent_trace_db::transaction_tests::open;
    use crate::services::agent_trace_db::{
        AgentObservationPayload, ClaudeRequestSource, ConsumptionKey, ExecutionObservationInsert,
        OpenCodeRequestSource, RequestKey, RequestOutcome, RequestUsage, TokenCounters, TurnKey,
        TurnOutcome, UsageSnapshotKey, UsageSnapshotSource,
    };
    use crate::services::observability::traits::NoopLogger;

    const CODEX_FIXTURE: &str = include_str!("fixtures/execution_observations/codex.jsonl");
    const CLAUDE_FIXTURE: &str = include_str!("fixtures/execution_observations/claude.jsonl");
    const PI_FIXTURE: &str = include_str!("fixtures/execution_observations/pi.jsonl");
    const OPENCODE_FIXTURE: &str = include_str!("fixtures/execution_observations/opencode.jsonl");
    const ID_MAX_CHARS: usize = 3_072;
    const LONG_MAX_CHARS: usize = 16_382;

    fn text(value: &str) -> String {
        value.to_string()
    }

    fn request(thread_id: &str, request_id: &str, attempt_number: u32) -> RequestKey {
        RequestKey::Codex {
            thread_id: text(thread_id),
            request_id: text(request_id),
            attempt_number,
        }
    }

    fn turn(thread_id: &str, turn_id: &str) -> TurnKey {
        TurnKey::Codex {
            thread_id: text(thread_id),
            turn_id: text(turn_id),
        }
    }

    fn insert(
        thread_id: &str,
        agent_id: Option<&str>,
        observed_at_ms: i64,
        payload: AgentObservationPayload,
    ) -> ExecutionObservationInsert {
        ExecutionObservationInsert {
            session_id: format!("cx_{thread_id}"),
            agent_id: agent_id.map(text),
            observed_at_ms,
            payload,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn codex_rows() -> Vec<ExecutionObservationInsert> {
        let root = "01a27a12-49b7-7b02-907f-5969e746c4df";
        let root_turn = turn(root, "01a27a12-5305-74f1-8a28-4a1e51296e4e");
        let sampling = request(root, "9dcea7d9-f143-4dcd-ae13-a1a9446f3ed5", 1);
        let retried = "01a27a14-a7e9-79a2-9e33-9726d39b062a";
        let interrupted = "01a27a12-b576-78e2-9032-2d1ea3c11bb6";
        let parent = "01a27a12-b573-7830-9d6b-26d834be3287";
        let child = "01a27a12-da21-7172-b278-a19320f430d9";
        vec![
            insert(
                root,
                None,
                1_797_344_353_056,
                AgentObservationPayload::TurnStarted {
                    turn: root_turn.clone(),
                },
            ),
            insert(
                root,
                None,
                1_797_344_353_101,
                AgentObservationPayload::RequestStarted {
                    request: sampling.clone(),
                    kind: text("sampling"),
                    model_id: Some(text("gpt-6-luna")),
                },
            ),
            insert(
                root,
                None,
                1_797_344_353_102,
                AgentObservationPayload::RequestTurnLinked {
                    request: sampling.clone(),
                    turn: root_turn,
                },
            ),
            insert(
                root,
                None,
                1_797_344_355_412,
                AgentObservationPayload::RequestEnded {
                    request: sampling,
                    kind: text("sampling"),
                    model_id: Some(text("gpt-6-luna")),
                    outcome: RequestOutcome::Completed,
                    response_id: Some(text(
                        "resp_03265e198db223ac016b214c61689087d29391803e840fc47c",
                    )),
                    api_request_id: None,
                    provider_request_id: None,
                    started_at_ms: None,
                    error: None,
                    usage: RequestUsage::Final(TokenCounters {
                        input_tokens: Some(12_010),
                        output_tokens: Some(82),
                        cache_read_tokens: Some(9_472),
                        cache_write_tokens: Some(0),
                        reasoning_tokens: Some(0),
                        total_tokens: Some(12_092),
                    }),
                },
            ),
            insert(
                root,
                None,
                1_797_344_357_020,
                AgentObservationPayload::RequestStarted {
                    request: request(root, "3c8f1e52-7a6d-4b19-8e02-d5f4a7c93b61", 1),
                    kind: text("foreground_compaction"),
                    model_id: None,
                },
            ),
            insert(
                retried,
                None,
                1_797_344_461_230,
                AgentObservationPayload::RequestEnded {
                    request: request(retried, "8dc53416-00cd-4828-9675-26de996089da", 2),
                    kind: text("sampling"),
                    model_id: Some(text("gpt-6-luna")),
                    outcome: RequestOutcome::Failed,
                    response_id: None,
                    api_request_id: None,
                    provider_request_id: None,
                    started_at_ms: None,
                    error: Some(text(
                        "stream disconnected before completion: idle timeout waiting for SSE",
                    )),
                    usage: RequestUsage::Unreported,
                },
            ),
            insert(
                interrupted,
                None,
                1_797_344_370_881,
                AgentObservationPayload::RequestEnded {
                    request: request(interrupted, "60912408-3304-47e8-8b42-d4a1491aab64", 1),
                    kind: text("sampling"),
                    model_id: Some(text("gpt-6-luna")),
                    outcome: RequestOutcome::Cancelled,
                    response_id: None,
                    api_request_id: None,
                    provider_request_id: None,
                    started_at_ms: None,
                    error: None,
                    usage: RequestUsage::Unreported,
                },
            ),
            insert(
                parent,
                Some(child),
                1_797_344_380_540,
                AgentObservationPayload::RequestTurnLinked {
                    request: request(child, "59f3e7fb-df15-4216-bcdc-a67f98e0c9f0", 1),
                    turn: turn(child, "01a27a12-da39-7113-80f0-f36a1f84578a"),
                },
            ),
            insert(
                interrupted,
                None,
                1_797_344_370_902,
                AgentObservationPayload::TurnEnded {
                    turn: turn(interrupted, "01a27a12-bc00-76a3-9f30-4eb23c91f1d9"),
                    outcome: TurnOutcome::Interrupted,
                },
            ),
        ]
    }

    fn claude_api_message(native_id: &str) -> RequestKey {
        RequestKey::Claude {
            source: ClaudeRequestSource::ApiMessage,
            native_id: text(native_id),
        }
    }

    fn claude_turn(prompt_id: &str) -> TurnKey {
        TurnKey::Claude {
            prompt_id: text(prompt_id),
        }
    }

    fn claude_insert(
        session_id: &str,
        agent_id: Option<&str>,
        observed_at_ms: i64,
        payload: AgentObservationPayload,
    ) -> ExecutionObservationInsert {
        ExecutionObservationInsert {
            session_id: text(session_id),
            agent_id: agent_id.map(text),
            observed_at_ms,
            payload,
        }
    }

    fn claude_counters(
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
    ) -> TokenCounters {
        TokenCounters {
            input_tokens: Some(input),
            output_tokens: Some(output),
            cache_read_tokens: Some(cache_read),
            cache_write_tokens: Some(cache_write),
            reasoning_tokens: None,
            total_tokens: None,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn claude_rows() -> Vec<ExecutionObservationInsert> {
        let sequential = "bf9cb259-174f-4970-ba24-7880ff7a0ad2";
        let sequential_turn = claude_turn("c9c65e63-6ce6-49a2-858d-24bb1b5ad121");
        let sequential_request = claude_api_message("msg_011Ci3dm1MnmPf8N1wAkZera");
        let background = "ab49d647-59df-494a-83d1-6bfb7d0840ca";
        let subagent = "a2064ec8d17ac8933";
        let subagent_request = claude_api_message("msg_011Ci3doi4ZeHEf3J6Xr6LJc");
        let interrupted = "7baf5eca-29fa-499c-b635-7721374b100b";
        let compacted = "6d82e3ff-8abb-427b-a1ed-bc5f7a8d2a69";
        let synthetic = "synthetic-supersession-session";
        let synthetic_request = claude_api_message("msg_synthetic_supersession");
        let synthetic_snapshot = |observed_at_ms, outcome, usage| {
            claude_insert(
                synthetic,
                None,
                observed_at_ms,
                AgentObservationPayload::RequestEnded {
                    request: synthetic_request.clone(),
                    kind: text("assistant_message"),
                    model_id: Some(text("claude-haiku-5-5")),
                    outcome,
                    response_id: None,
                    api_request_id: Some(text("synthetic-api-request")),
                    provider_request_id: Some(text("req_synthetic_supersession")),
                    started_at_ms: Some(1_797_343_700_000),
                    error: None,
                    usage,
                },
            )
        };
        vec![
            claude_insert(
                sequential,
                None,
                1_797_343_321_510,
                AgentObservationPayload::TurnStarted {
                    turn: sequential_turn.clone(),
                },
            ),
            claude_insert(
                sequential,
                None,
                1_797_343_324_380,
                AgentObservationPayload::RequestEnded {
                    request: sequential_request.clone(),
                    kind: text("assistant_message"),
                    model_id: Some(text("claude-haiku-5-5")),
                    outcome: RequestOutcome::Completed,
                    response_id: None,
                    api_request_id: Some(text("b71dae9d-471b-49d9-aa5c-d1d5c6d2fdc8")),
                    provider_request_id: Some(text("req_011Ci3dm1G5fn6HRgxUHQwRC")),
                    started_at_ms: Some(1_797_343_321_992),
                    error: None,
                    usage: RequestUsage::Final(claude_counters(2, 85, 0, 19_090)),
                },
            ),
            claude_insert(
                sequential,
                None,
                1_797_343_324_381,
                AgentObservationPayload::RequestTurnLinked {
                    request: sequential_request,
                    turn: sequential_turn.clone(),
                },
            ),
            claude_insert(
                sequential,
                None,
                1_797_343_324_382,
                AgentObservationPayload::TurnEnded {
                    turn: sequential_turn,
                    outcome: TurnOutcome::Completed,
                },
            ),
            claude_insert(
                background,
                Some(subagent),
                1_797_343_360_120,
                AgentObservationPayload::RequestEnded {
                    request: subagent_request.clone(),
                    kind: text("assistant_message"),
                    model_id: Some(text("claude-haiku-5-5")),
                    outcome: RequestOutcome::Completed,
                    response_id: None,
                    api_request_id: Some(text("06bcd38f-ec6d-4728-b8f2-45d0533c0cbd")),
                    provider_request_id: Some(text("req_011Ci3dohzqobWz9Cpeej333")),
                    started_at_ms: Some(1_797_343_358_654),
                    error: None,
                    usage: RequestUsage::Final(claude_counters(2, 83, 0, 11_947)),
                },
            ),
            claude_insert(
                background,
                Some(subagent),
                1_797_343_360_121,
                AgentObservationPayload::RequestTurnLinked {
                    request: subagent_request,
                    turn: claude_turn("ee80230a-4969-4ce0-aa35-f71046ddfe0c"),
                },
            ),
            claude_insert(
                interrupted,
                None,
                1_797_343_400_215,
                AgentObservationPayload::TurnEnded {
                    turn: claude_turn("116d91f8-7102-49d3-aa9a-fb3e6fe439be"),
                    outcome: TurnOutcome::Interrupted,
                },
            ),
            claude_insert(
                compacted,
                None,
                1_797_343_579_300,
                AgentObservationPayload::RequestEnded {
                    request: claude_api_message("msg_011Ci3e5t2J35jWcWTrFUH19"),
                    kind: text("assistant_message"),
                    model_id: Some(text("claude-haiku-5-5")),
                    outcome: RequestOutcome::Unknown,
                    response_id: None,
                    api_request_id: Some(text("cb1164e1-a528-42c3-8125-1b5f68203ff6")),
                    provider_request_id: Some(text("req_011Ci3e5su6hJ28ZVhVgdifW")),
                    started_at_ms: Some(1_797_343_578_051),
                    error: None,
                    usage: RequestUsage::Provisional(claude_counters(2, 2, 18_014, 93)),
                },
            ),
            claude_insert(
                compacted,
                None,
                1_797_343_605_840,
                AgentObservationPayload::RequestEnded {
                    request: RequestKey::Claude {
                        source: ClaudeRequestSource::ModelCall,
                        native_id: text("req_011Ci3e69wkd1JTxkxKb12F1"),
                    },
                    kind: text("compact"),
                    model_id: Some(text("claude-haiku-5-5")),
                    outcome: RequestOutcome::Completed,
                    response_id: None,
                    api_request_id: None,
                    provider_request_id: None,
                    started_at_ms: None,
                    error: None,
                    usage: RequestUsage::Final(claude_counters(1_895, 1_775, 18_107, 390)),
                },
            ),
            synthetic_snapshot(
                1_797_343_700_500,
                RequestOutcome::Unknown,
                RequestUsage::Provisional(claude_counters(3, 1, 12_000, 40)),
            ),
            synthetic_snapshot(
                1_797_343_702_000,
                RequestOutcome::Completed,
                RequestUsage::Final(claude_counters(3, 214, 12_000, 40)),
            ),
        ]
    }

    fn pi_request(session_id: &str, entry_id: &str) -> RequestKey {
        RequestKey::Pi {
            session_id: text(session_id),
            entry_id: text(entry_id),
        }
    }

    fn pi_turn(session_id: &str, entry_id: &str) -> TurnKey {
        TurnKey::Pi {
            session_id: text(session_id),
            entry_id: text(entry_id),
        }
    }

    fn pi_insert(
        session_id: &str,
        observed_at_ms: i64,
        payload: AgentObservationPayload,
    ) -> ExecutionObservationInsert {
        ExecutionObservationInsert {
            session_id: format!("pi_{session_id}"),
            agent_id: None,
            observed_at_ms,
            payload,
        }
    }

    fn pi_counters(
        [input, output, cache_read, cache_write, total]: [u64; 5],
        reasoning: Option<u64>,
    ) -> TokenCounters {
        TokenCounters {
            input_tokens: Some(input),
            output_tokens: Some(output),
            cache_read_tokens: Some(cache_read),
            cache_write_tokens: Some(cache_write),
            reasoning_tokens: reasoning,
            total_tokens: Some(total),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn pi_rows() -> Vec<ExecutionObservationInsert> {
        let session = "01a27a07-a668-74c2-8b1c-75757ab62ccd";
        let fork = "01a27a09-a604-73d1-9788-8a18501a5ef7";
        let compacted = "01a2710c-8403-70e3-8dec-17354e16c608";
        let steered = pi_turn(session, "e222544b");
        let aborted = pi_turn(session, "4da380c2");
        let forked = pi_turn(fork, "8a84ce8e");
        let ended = |session_id: &str,
                     entry_id: &str,
                     outcome,
                     response_id: Option<&str>,
                     started_at_ms,
                     usage| AgentObservationPayload::RequestEnded {
            request: pi_request(session_id, entry_id),
            kind: text("assistant_message"),
            model_id: Some(text("openai-codex/gpt-5.6-luna")),
            outcome,
            response_id: response_id.map(text),
            api_request_id: None,
            provider_request_id: None,
            started_at_ms: Some(started_at_ms),
            error: None,
            usage,
        };
        let linked =
            |request: RequestKey, turn: &TurnKey| AgentObservationPayload::RequestTurnLinked {
                request,
                turn: turn.clone(),
            };
        let input = |turn: &TurnKey, entry_id: &str, delivery: Option<&str>| {
            AgentObservationPayload::InputObserved {
                turn: turn.clone(),
                entry_id: text(entry_id),
                delivery: delivery.map(text),
            }
        };
        vec![
            pi_insert(
                session,
                1_797_343_660_430,
                AgentObservationPayload::TurnStarted {
                    turn: steered.clone(),
                },
            ),
            pi_insert(
                session,
                1_797_343_660_431,
                input(&steered, "e222544b", None),
            ),
            pi_insert(
                session,
                1_797_343_662_207,
                ended(
                    session,
                    "d8cb7761",
                    RequestOutcome::Completed,
                    Some("resp_057cc735f7939493016b2149ad186487d2ad2245d72e83a4c5"),
                    1_797_343_660_431,
                    RequestUsage::Final(pi_counters([28, 26, 1_409, 0, 1_463], Some(0))),
                ),
            ),
            pi_insert(
                session,
                1_797_343_662_208,
                linked(pi_request(session, "d8cb7761"), &steered),
            ),
            pi_insert(
                session,
                1_797_343_683_379,
                input(&steered, "8424db2b", Some("steer")),
            ),
            pi_insert(
                session,
                1_797_343_683_380,
                ended(
                    session,
                    "18993daa",
                    RequestOutcome::Completed,
                    Some("resp_057cc735f7939493016b2149c292b087d2a54ce33deb83a09a"),
                    1_797_343_682_226,
                    RequestUsage::Final(pi_counters([61, 7, 1_434, 0, 1_502], Some(0))),
                ),
            ),
            pi_insert(
                session,
                1_797_343_683_381,
                linked(pi_request(session, "18993daa"), &steered),
            ),
            pi_insert(
                session,
                1_797_343_683_390,
                AgentObservationPayload::TurnEnded {
                    turn: steered,
                    outcome: TurnOutcome::Completed,
                },
            ),
            pi_insert(
                session,
                1_797_343_705_044,
                AgentObservationPayload::TurnStarted {
                    turn: aborted.clone(),
                },
            ),
            pi_insert(
                session,
                1_797_343_705_045,
                input(&aborted, "4da380c2", None),
            ),
            pi_insert(
                session,
                1_797_343_705_046,
                ended(
                    session,
                    "23426073",
                    RequestOutcome::Completed,
                    Some("resp_057cc735f7939493016b2149d7de9c87d28be5a4dcaa10feb3"),
                    1_797_343_703_586,
                    RequestUsage::Final(pi_counters([29, 36, 1_589, 0, 1_654], Some(8))),
                ),
            ),
            pi_insert(
                session,
                1_797_343_705_047,
                linked(pi_request(session, "23426073"), &aborted),
            ),
            pi_insert(
                session,
                1_797_343_708_592,
                ended(
                    session,
                    "63634d6e",
                    RequestOutcome::Cancelled,
                    None,
                    1_797_343_708_590,
                    RequestUsage::Provisional(pi_counters([0, 0, 0, 0, 0], None)),
                ),
            ),
            pi_insert(
                session,
                1_797_343_708_593,
                linked(pi_request(session, "63634d6e"), &aborted),
            ),
            pi_insert(
                session,
                1_797_343_708_600,
                AgentObservationPayload::TurnEnded {
                    turn: aborted,
                    outcome: TurnOutcome::Interrupted,
                },
            ),
            pi_insert(
                fork,
                1_797_343_784_505,
                AgentObservationPayload::TurnStarted {
                    turn: forked.clone(),
                },
            ),
            pi_insert(fork, 1_797_343_784_506, input(&forked, "8a84ce8e", None)),
            pi_insert(
                fork,
                1_797_343_784_507,
                ended(
                    fork,
                    "e52c3262",
                    RequestOutcome::Completed,
                    Some("resp_057cc735f7939493016b214a276aa887d2a21ce4e1879cc1bb"),
                    1_797_343_782_490,
                    RequestUsage::Final(pi_counters([1_716, 16, 0, 0, 1_732], Some(8))),
                ),
            ),
            pi_insert(
                fork,
                1_797_343_784_508,
                linked(pi_request(fork, "e52c3262"), &forked),
            ),
            pi_insert(
                fork,
                1_797_343_784_520,
                AgentObservationPayload::TurnEnded {
                    turn: forked,
                    outcome: TurnOutcome::Completed,
                },
            ),
            pi_insert(
                compacted,
                1_797_192_984_190,
                AgentObservationPayload::SessionConsumptionObserved {
                    consumption: ConsumptionKey::Pi {
                        session_id: text(compacted),
                        entry_id: text("ec9240af"),
                    },
                    kind: text("compaction"),
                    model_id: None,
                    trigger: Some(text("manual")),
                    input_id: None,
                    outcome: None,
                    usage: RequestUsage::Final(pi_counters([245, 87, 0, 0, 332], Some(33))),
                },
            ),
        ]
    }

    fn opencode_request(session_id: &str, assistant_message_id: &str) -> RequestKey {
        RequestKey::OpenCode {
            session_id: text(session_id),
            source: OpenCodeRequestSource::AssistantMessage,
            native_id: text(assistant_message_id),
        }
    }

    fn opencode_turn(session_id: &str, first_user_message_id: &str) -> TurnKey {
        TurnKey::OpenCode {
            session_id: text(session_id),
            first_user_message_id: text(first_user_message_id),
        }
    }

    fn opencode_insert(
        session_id: &str,
        observed_at_ms: i64,
        payload: AgentObservationPayload,
    ) -> ExecutionObservationInsert {
        ExecutionObservationInsert {
            session_id: format!("oc_{session_id}"),
            agent_id: None,
            observed_at_ms,
            payload,
        }
    }

    fn opencode_counters(
        [input, output, reasoning, cache_read, cache_write]: [u64; 5],
    ) -> TokenCounters {
        TokenCounters {
            input_tokens: Some(input),
            output_tokens: Some(output),
            cache_read_tokens: Some(cache_read),
            cache_write_tokens: Some(cache_write),
            reasoning_tokens: Some(reasoning),
            total_tokens: None,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn opencode_rows() -> Vec<ExecutionObservationInsert> {
        let root = "ses_d8ef80bd6ffeQM1E4MBv7Fe7bZ";
        let child = "ses_d8ef8002dffexERRuE2b6CdcDz";
        let compacted = "ses_d8eef9d63ffeDHpBrz3NL7olXe";
        let interrupted = "ses_d8ef43764ffeBY3L3e702TSQND";
        let auto_compacted = "ses_d5b16ac4cffeBakSz4LlyXf05U";
        let root_turn = opencode_turn(root, "msg_27107f4360018AimcfpYM67krP");
        let root_request = opencode_request(root, "msg_27107f587001tEg2OxfcyAwLa7");
        let child_request = opencode_request(child, "msg_271081391001HO7JIIF3y8lBkb");
        let interrupted_turn = opencode_turn(interrupted, "msg_2710bc8b4001RNKlhr7Hp1Vr3j");
        let interrupted_request = opencode_request(interrupted, "msg_2710bca0d0010ojsZgZQ7OUUD5");
        let model = "opencode/deepseek-v4.1-flash-free";
        let ended = |request: &RequestKey, outcome, started_at_ms, error: Option<&str>, tokens| {
            AgentObservationPayload::RequestEnded {
                request: request.clone(),
                kind: text("assistant_message"),
                model_id: Some(text(model)),
                outcome,
                response_id: None,
                api_request_id: None,
                provider_request_id: None,
                started_at_ms: Some(started_at_ms),
                error: error.map(text),
                usage: RequestUsage::Final(opencode_counters(tokens)),
            }
        };
        let linked =
            |request: &RequestKey, turn: &TurnKey| AgentObservationPayload::RequestTurnLinked {
                request: request.clone(),
                turn: turn.clone(),
            };
        let snapshot = |session_id: &str, event_id: &str, tokens| {
            AgentObservationPayload::SessionUsageReported {
                snapshot: UsageSnapshotKey::OpenCode {
                    session_id: text(session_id),
                    event_id: text(event_id),
                },
                source: UsageSnapshotSource::SessionUsageUpdated,
                tokens: opencode_counters(tokens),
            }
        };
        vec![
            opencode_insert(
                root,
                1_797_192_676_736,
                AgentObservationPayload::TurnStarted {
                    turn: root_turn.clone(),
                },
            ),
            opencode_insert(
                root,
                1_797_192_676_737,
                AgentObservationPayload::InputObserved {
                    turn: root_turn.clone(),
                    entry_id: text("msg_27107f4360018AimcfpYM67krP"),
                    delivery: Some(text("steer")),
                },
            ),
            opencode_insert(
                root,
                1_797_192_678_478,
                AgentObservationPayload::RequestStarted {
                    request: root_request.clone(),
                    kind: text("assistant_message"),
                    model_id: Some(text(model)),
                },
            ),
            opencode_insert(root, 1_797_192_678_479, linked(&root_request, &root_turn)),
            opencode_insert(
                root,
                1_797_192_679_413,
                ended(
                    &root_request,
                    RequestOutcome::Completed,
                    1_797_192_676_747,
                    None,
                    [4_303, 152, 0, 768, 0],
                ),
            ),
            opencode_insert(
                root,
                1_797_192_679_414,
                snapshot(
                    root,
                    "evt_27107ffec001FmRYsHt8BS9nHe",
                    [4_424, 162, 107, 1_152, 0],
                ),
            ),
            opencode_insert(
                child,
                1_797_192_686_600,
                ended(
                    &child_request,
                    RequestOutcome::Completed,
                    1_797_192_684_437,
                    None,
                    [265, 50, 0, 4_224, 0],
                ),
            ),
            opencode_insert(child, 1_797_192_686_601, linked(&child_request, &root_turn)),
            opencode_insert(
                child,
                1_797_192_686_602,
                snapshot(
                    child,
                    "evt_271081c02001DQfl6ckISeGMsi",
                    [3_849, 205, 85, 9_088, 0],
                ),
            ),
            opencode_insert(
                root,
                1_797_192_689_031,
                AgentObservationPayload::TurnEnded {
                    turn: root_turn,
                    outcome: TurnOutcome::Completed,
                },
            ),
            opencode_insert(
                compacted,
                1_797_193_240_242,
                snapshot(
                    compacted,
                    "evt_271108eae001Ubvb60J29VDIDZ",
                    [9_605, 307, 209, 6_912, 0],
                ),
            ),
            opencode_insert(
                compacted,
                1_797_193_240_243,
                AgentObservationPayload::SessionConsumptionObserved {
                    consumption: ConsumptionKey::OpenCode {
                        session_id: text(compacted),
                        event_id: text("evt_271108eae002Re1iscpjw9pahX"),
                    },
                    kind: text("compaction"),
                    model_id: Some(text("opencode/big-pickle")),
                    trigger: Some(text("manual")),
                    input_id: Some(text("msg_2711085cb0010274HZULdS6Cfp")),
                    outcome: Some(RequestOutcome::Completed),
                    usage: RequestUsage::Final(opencode_counters([5_017, 200, 0, 768, 0])),
                },
            ),
            opencode_insert(
                interrupted,
                1_797_192_927_750,
                AgentObservationPayload::TurnStarted {
                    turn: interrupted_turn.clone(),
                },
            ),
            opencode_insert(
                interrupted,
                1_797_192_934_190,
                ended(
                    &interrupted_request,
                    RequestOutcome::Cancelled,
                    1_797_192_927_761,
                    Some("aborted: Step interrupted"),
                    [4_281, 66, 147, 768, 0],
                ),
            ),
            opencode_insert(
                interrupted,
                1_797_192_934_191,
                linked(&interrupted_request, &interrupted_turn),
            ),
            opencode_insert(
                interrupted,
                1_797_192_934_192,
                AgentObservationPayload::TurnEnded {
                    turn: interrupted_turn,
                    outcome: TurnOutcome::Interrupted,
                },
            ),
            opencode_insert(
                auto_compacted,
                1_798_063_091_425,
                AgentObservationPayload::SessionConsumptionObserved {
                    consumption: ConsumptionKey::OpenCode {
                        session_id: text(auto_compacted),
                        event_id: text("evt_2a4e96eb30013bSrTPEgQsTSzn"),
                    },
                    kind: text("compaction"),
                    model_id: Some(text(model)),
                    trigger: Some(text("auto")),
                    input_id: None,
                    outcome: Some(RequestOutcome::Completed),
                    usage: RequestUsage::Final(opencode_counters([4_792, 233, 278, 2_560, 0])),
                },
            ),
        ]
    }

    fn fixture_rows(fixture: &str) -> Vec<Value> {
        fixture
            .lines()
            .map(|line| serde_json::from_str(line).expect("fixture row"))
            .collect()
    }

    async fn exported_rows(db: &RepositoryAgentTraceDb) -> Vec<Value> {
        AgentTraceExportReader::new(db, &NoopLogger)
            .read_agent_observations_after(0, 100)
            .await
            .expect("observations")
            .into_iter()
            .map(|row| serde_json::to_value(row).expect("row JSON"))
            .collect()
    }

    async fn insert_raw(db: &RepositoryAgentTraceDb, observation_id: &str, payload: &Value) {
        db.execute(
            "INSERT INTO agent_observations (observation_id, session_id, harness, observed_at_ms, payload) VALUES (?1, 'cx_s', 'codex', 1, ?2)",
            (observation_id, payload.to_string()),
        )
        .await
        .expect("insert raw observation");
    }

    #[tokio::test]
    async fn every_execution_type_exports_exactly_the_codex_contract_fixture() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        db.insert_execution_observations(codex_rows())
            .await
            .expect("insert execution observations");

        assert_eq!(exported_rows(&db).await, fixture_rows(CODEX_FIXTURE));
    }

    #[tokio::test]
    async fn every_claude_execution_shape_exports_exactly_the_claude_contract_fixture() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        db.insert_execution_observations(claude_rows())
            .await
            .expect("insert execution observations");

        assert_eq!(exported_rows(&db).await, fixture_rows(CLAUDE_FIXTURE));
    }

    #[tokio::test]
    async fn every_pi_execution_shape_exports_exactly_the_pi_contract_fixture() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        db.insert_execution_observations(pi_rows())
            .await
            .expect("insert execution observations");
        let replayed = db
            .insert_execution_observations(pi_rows())
            .await
            .expect("replay execution observations");

        assert_eq!(replayed, 0);
        assert_eq!(exported_rows(&db).await, fixture_rows(PI_FIXTURE));
    }

    #[tokio::test]
    async fn opencode_execution_rows_export_exactly_the_opencode_contract_fixture() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        db.insert_execution_observations(opencode_rows())
            .await
            .expect("insert execution observations");

        assert_eq!(exported_rows(&db).await, fixture_rows(OPENCODE_FIXTURE));
    }

    #[tokio::test]
    async fn opencode_request_projection_withholds_invalid_native_ids_and_the_earlier_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let at_id_bound = "i".repeat(ID_MAX_CHARS);
        let over_id_bound = "i".repeat(ID_MAX_CHARS + 1);
        let linked = |request: Value| {
            json!({"type":"request_turn_linked","request":request,
                   "turn":{"harness":"opencode","session_id":"s","first_user_message_id":"u"}})
        };
        let request = |source: &str, native_id: &str| json!({"harness":"opencode","session_id":"s","source":source,"native_id":native_id});
        let stored = [
            linked(request("assistant_message", "")),
            linked(request("assistant_message", &over_id_bound)),
            linked(request("api_message", "m")),
            linked(json!({"harness":"opencode","session_id":"s","assistant_message_id":"m"})),
            linked(request("assistant_message", &at_id_bound)),
        ];
        for (index, payload) in stored.iter().enumerate() {
            insert_raw(&db, &format!("o{index}"), payload).await;
        }

        let exported: Vec<Value> = exported_rows(&db)
            .await
            .into_iter()
            .map(|row| {
                serde_json::from_str(row["payload"].as_str().expect("payload")).expect("JSON")
            })
            .collect();

        assert_eq!(exported, [stored[4].clone()]);
    }

    #[tokio::test]
    async fn opencode_compaction_projection_requires_a_valid_input_id_for_a_request() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let at_id_bound = "i".repeat(ID_MAX_CHARS);
        let over_id_bound = "i".repeat(ID_MAX_CHARS + 1);
        let compaction = |fields: Value| {
            let mut payload = json!({"type":"session_consumption_observed",
                "consumption":{"harness":"opencode","session_id":"s","event_id":"e"},
                "kind":"compaction","model_id":"p/m","trigger":"manual",
                "usage":{"state":"final","input_tokens":9_007_199_254_740_992_u64,"output_tokens":3}});
            for (key, value) in fields.as_object().expect("fields") {
                payload[key] = value.clone();
            }
            payload
        };
        let request = |native_id: &str, outcome: &str| {
            json!({"type":"request_ended",
                   "request":{"harness":"opencode","session_id":"s","source":"compaction_input","native_id":native_id},
                   "kind":"compaction","model_id":"p/m","outcome":outcome,
                   "usage":{"state":"final","output_tokens":3}})
        };
        let stored = [
            compaction(json!({"input_id":"","outcome":"completed"})),
            compaction(json!({"input_id":over_id_bound,"outcome":"completed"})),
            compaction(json!({"input_id":at_id_bound,"outcome":"completed"})),
            compaction(json!({"input_id":"a","outcome":"cancelled"})),
            compaction(json!({"input_id":"b","outcome":"failed"})),
            compaction(json!({"input_id":"c"})),
            compaction(json!({"outcome":"failed"})),
        ];
        for (index, payload) in stored.iter().enumerate() {
            insert_raw(&db, &format!("o{index}"), payload).await;
        }

        let exported: Vec<(Value, Value)> = exported_rows(&db)
            .await
            .into_iter()
            .map(|row| {
                let payload = serde_json::from_str(row["payload"].as_str().expect("payload"));
                (row["observationId"].clone(), payload.expect("JSON"))
            })
            .collect();

        assert_eq!(
            exported,
            [
                (json!("o2"), request(&at_id_bound, "completed")),
                (json!("o3"), request("a", "cancelled")),
                (json!("o4"), request("b", "failed")),
                (json!("o5"), request("c", "unknown")),
                (
                    json!("o6"),
                    compaction(
                        json!({"outcome":"failed","usage":{"state":"final","output_tokens":3}})
                    )
                ),
            ]
        );
    }

    #[tokio::test]
    async fn usage_snapshot_projection_withholds_invalid_identity_and_omits_unsafe_counters() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let over_id_bound = "i".repeat(ID_MAX_CHARS + 1);
        let snapshot = |session_id: &str, event_id: &str, source: &str, input: u64| {
            json!({"type":"session_usage_reported",
                   "snapshot":{"harness":"opencode","session_id":session_id,"event_id":event_id},
                   "source":source,"tokens":{"input_tokens":input,"output_tokens":0}})
        };
        let source = "session.usage.updated";
        let stored = [
            snapshot("", "e", source, 1),
            snapshot("s", &over_id_bound, source, 1),
            snapshot("s", "e", "session.idle", 1),
            snapshot("s", "e", source, 9_007_199_254_740_991),
            snapshot("s", "e", source, 9_007_199_254_740_992),
        ];
        for (index, payload) in stored.iter().enumerate() {
            insert_raw(&db, &format!("o{index}"), payload).await;
        }

        let exported: Vec<Value> = exported_rows(&db)
            .await
            .into_iter()
            .map(|row| {
                serde_json::from_str(row["payload"].as_str().expect("payload")).expect("JSON")
            })
            .collect();

        assert_eq!(
            exported,
            [
                stored[3].clone(),
                json!({"type":"session_usage_reported",
                       "snapshot":{"harness":"opencode","session_id":"s","event_id":"e"},
                       "source":source,"tokens":{"output_tokens":0}}),
            ]
        );
    }

    #[tokio::test]
    async fn pi_execution_projection_withholds_invalid_native_ids_and_omits_invalid_optional_fields(
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let over_id_bound = "i".repeat(ID_MAX_CHARS + 1);
        let key = |entry_id: &str| json!({"harness":"pi","session_id":"s","entry_id":entry_id});
        let input = |entry_id: &str, delivery: &str| json!({"type":"input_observed","turn":key("t"),"entry_id":entry_id,"delivery":delivery});
        let consumption = |kind: &str, text: &str, total: u64| {
            json!({"type":"session_consumption_observed","consumption":key("c"),"kind":kind,
                   "model_id":text,"trigger":text,"usage":{"state":"final","output_tokens":3,"total_tokens":total}})
        };
        let withheld = [
            json!({"type":"input_observed","turn":key(""),"entry_id":"e"}),
            input(&over_id_bound, "steer"),
            json!({"type":"session_consumption_observed","consumption":key(&over_id_bound),"kind":"compaction","usage":{"state":"unreported"}}),
            consumption("", "manual", 3),
        ];
        let kept = [
            input("e", "followUp"),
            input("e", &over_id_bound),
            consumption("compaction", "manual", 3),
            consumption("compaction", "", 9_007_199_254_740_992),
        ];
        for (index, payload) in withheld.iter().chain(&kept).enumerate() {
            insert_raw(&db, &format!("o{index}"), payload).await;
        }

        let exported: Vec<Value> = exported_rows(&db)
            .await
            .into_iter()
            .map(|row| {
                serde_json::from_str(row["payload"].as_str().expect("payload")).expect("JSON")
            })
            .collect();

        assert_eq!(
            exported,
            vec![
                kept[0].clone(),
                json!({"type":"input_observed","turn":key("t"),"entry_id":"e"}),
                kept[2].clone(),
                json!({"type":"session_consumption_observed","consumption":key("c"),"kind":"compaction",
                       "usage":{"state":"final","output_tokens":3}}),
            ]
        );
    }

    #[tokio::test]
    async fn execution_projection_withholds_invalid_identifiers_and_omits_invalid_optional_fields()
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let at_id_bound = "i".repeat(ID_MAX_CHARS);
        let over_id_bound = "i".repeat(ID_MAX_CHARS + 1);
        let request = |thread_id: &str, request_id: &str| json!({"harness":"codex","thread_id":thread_id,"request_id":request_id,"attempt_number":1});
        let turn = |turn_id: &str| json!({"harness":"codex","thread_id":"t","turn_id":turn_id});
        let usage = |total: u64| json!({"state":"provisional","input_tokens":9_007_199_254_740_991_u64,"total_tokens":total});
        let withheld = [
            json!({"type":"turn_started","turn":{"harness":"codex","thread_id":"","turn_id":"u"}}),
            json!({"type":"turn_ended","turn":turn(&over_id_bound),"outcome":"completed"}),
            json!({"type":"request_started","request":request("t", ""),"kind":"sampling"}),
            json!({"type":"request_started","request":request("t", "r"),"kind":""}),
            json!({"type":"request_ended","request":request("t", "r"),"kind":over_id_bound,"outcome":"failed","usage":{"state":"unreported"}}),
            json!({"type":"request_turn_linked","request":request(&over_id_bound, "r"),"turn":turn("u")}),
        ];
        let at_bound = [
            json!({"type":"turn_started","turn":turn(&at_id_bound)}),
            json!({"type":"request_turn_linked","request":request(&at_id_bound, &at_id_bound),"turn":turn(&at_id_bound)}),
            json!({"type":"request_ended","request":request("t", "r"),"kind":"sampling","model_id":at_id_bound,"outcome":"failed",
                   "response_id":at_id_bound,"error":"e".repeat(LONG_MAX_CHARS),"usage":usage(0)}),
        ];
        let over_optional_bounds = [
            json!({"type":"request_ended","request":request("t", "r"),"kind":"sampling","model_id":over_id_bound,"outcome":"failed",
                   "response_id":over_id_bound,"error":"e".repeat(LONG_MAX_CHARS + 1),"usage":usage(9_007_199_254_740_992)}),
            json!({"type":"request_ended","request":request("t", "r"),"kind":"sampling","outcome":"completed","response_id":"","usage":{"state":"unreported"}}),
            json!({"type":"request_started","request":request("t", "r"),"kind":"sampling","model_id":over_id_bound}),
        ];
        for (index, payload) in withheld
            .iter()
            .chain(&at_bound)
            .chain(&over_optional_bounds)
            .enumerate()
        {
            insert_raw(&db, &format!("o{index}"), payload).await;
        }

        let exported: Vec<Value> = exported_rows(&db)
            .await
            .into_iter()
            .map(|row| {
                serde_json::from_str(row["payload"].as_str().expect("payload")).expect("JSON")
            })
            .collect();

        let mut expected = at_bound.to_vec();
        expected.extend([
            json!({"type":"request_ended","request":request("t", "r"),"kind":"sampling","outcome":"failed",
                   "usage":{"state":"provisional","input_tokens":9_007_199_254_740_991_u64}}),
            json!({"type":"request_ended","request":request("t", "r"),"kind":"sampling","outcome":"completed","usage":{"state":"unreported"}}),
            json!({"type":"request_started","request":request("t", "r"),"kind":"sampling"}),
        ]);
        assert_eq!(exported, expected);
    }

    #[tokio::test]
    async fn claude_execution_projection_withholds_invalid_native_ids_and_omits_invalid_timing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        let over_id_bound = "i".repeat(ID_MAX_CHARS + 1);
        let request = |native_id: &str| json!({"harness":"claude","source":"api_message","native_id":native_id});
        let turn = |prompt_id: &str| json!({"harness":"claude","prompt_id":prompt_id});
        let ended = |api_request_id: &str, started_at_ms: Value| {
            json!({"type":"request_ended","request":request("msg_a"),"kind":"assistant_message","outcome":"unknown",
                   "api_request_id":api_request_id,"provider_request_id":api_request_id,
                   "started_at_ms":started_at_ms,"usage":{"state":"provisional","output_tokens":2}})
        };
        let withheld = [
            json!({"type":"turn_started","turn":turn("")}),
            json!({"type":"request_turn_linked","request":request(&over_id_bound),"turn":turn("p")}),
        ];
        let kept = [
            json!({"type":"request_turn_linked","request":request("msg_a"),"turn":turn("p")}),
            ended("ref", json!(9_007_199_254_740_991_i64)),
            ended(&over_id_bound, json!(-1)),
            ended("", json!(9_007_199_254_740_992_i64)),
        ];
        for (index, payload) in withheld.iter().chain(&kept).enumerate() {
            insert_raw(&db, &format!("o{index}"), payload).await;
        }

        let exported: Vec<Value> = exported_rows(&db)
            .await
            .into_iter()
            .map(|row| {
                serde_json::from_str(row["payload"].as_str().expect("payload")).expect("JSON")
            })
            .collect();

        let without_optional = json!({"type":"request_ended","request":request("msg_a"),"kind":"assistant_message",
                                       "outcome":"unknown","usage":{"state":"provisional","output_tokens":2}});
        assert_eq!(
            exported,
            vec![
                kept[0].clone(),
                kept[1].clone(),
                without_optional.clone(),
                without_optional
            ]
        );
    }
}

#[cfg(test)]
mod part_metadata_export {
    use serde_json::{json, Value};

    use super::AgentTraceExportReader;
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::agent_trace_db::transaction_tests::open;
    use crate::services::agent_trace_db::{
        InsertMessageInsert, InsertPartInsert, MessageRole, PartType, ToolCallId,
    };
    use crate::services::observability::traits::NoopLogger;

    const LONG: usize = 16_384;
    const ID_BOUND: usize = 3_074;

    type Metadata<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);

    async fn write_part(
        db: &mut RepositoryAgentTraceDb,
        message_id: &str,
        part_type: PartType,
        text: &str,
        (tool_call_id, agent_id, agent_type): Metadata<'_>,
    ) {
        let inserted = db
            .insert_conversation_event(
                InsertMessageInsert {
                    session_id: String::from("session"),
                    message_id: message_id.to_owned(),
                    role: MessageRole::Assistant,
                    generated_at_unix_ms: 7,
                },
                InsertPartInsert {
                    part_type,
                    text: text.to_owned(),
                    session_id: String::from("session"),
                    message_id: message_id.to_owned(),
                    generated_at_unix_ms: 7,
                    tool_call_id: tool_call_id.map(ToolCallId::new),
                    agent_id: agent_id.map(str::to_owned),
                    agent_type: agent_type.map(str::to_owned),
                },
            )
            .await
            .expect("insert conversation event");
        assert!(inserted);
    }

    async fn exported_json(db: &RepositoryAgentTraceDb) -> Vec<String> {
        AgentTraceExportReader::new(db, &NoopLogger)
            .read_parts_after(0, 100)
            .await
            .expect("read parts")
            .iter()
            .map(|row| serde_json::to_string(row).expect("serialize part row"))
            .collect()
    }

    fn encoded(text: &str) -> usize {
        Value::from(text).to_string().len()
    }

    #[tokio::test]
    async fn part_metadata_exports_as_optional_keys_omitted_when_absent_empty_or_over_bound() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut db = open(&dir.path().join("agent-trace.db")).await;
        let at_bound = "i".repeat(ID_BOUND - 2);
        assert_eq!(encoded(&at_bound), ID_BOUND);
        let over_bound = format!("{at_bound}i");
        let escaped_over_bound = "\"".repeat((ID_BOUND - 2) / 2 + 1);
        assert!(escaped_over_bound.len() < ID_BOUND && encoded(&escaped_over_bound) > ID_BOUND);
        let parts: [(&str, PartType, &str, Metadata); 6] = [
            ("m-plain", PartType::Text, "hello", (None, None, None)),
            (
                "m-all",
                PartType::Reasoning,
                "thinking",
                (Some("toolu_01"), Some("agent-7"), Some("Explore")),
            ),
            (
                "m-tool-only",
                PartType::Reasoning,
                "main agent",
                (Some("toolu_02"), None, None),
            ),
            (
                "m-empty",
                PartType::Reasoning,
                "a",
                (Some(""), None, Some("")),
            ),
            (
                "m-over",
                PartType::Reasoning,
                "b",
                (Some(&over_bound), None, Some(&escaped_over_bound)),
            ),
            (
                "m-at-bound",
                PartType::Reasoning,
                "c",
                (Some(&at_bound), None, Some("Plan")),
            ),
        ];
        for (message_id, part_type, text, metadata) in parts {
            write_part(&mut db, message_id, part_type, text, metadata).await;
        }

        let exported = exported_json(&db).await;

        assert_eq!(
            exported[0],
            r#"{"sourceRowId":1,"sessionId":"session","messageId":"m-plain","type":"text","text":"hello","generatedAtUnixMs":7}"#
        );
        let exported: Vec<Value> = exported[1..]
            .iter()
            .map(|row| serde_json::from_str(row).expect("JSON"))
            .collect();
        assert_eq!(
            exported,
            [
                json!({"sourceRowId":2,"sessionId":"session","messageId":"m-all","type":"reasoning","text":"thinking","generatedAtUnixMs":7,
                       "toolCallId":"toolu_01","agentId":"agent-7","agentType":"Explore"}),
                json!({"sourceRowId":3,"sessionId":"session","messageId":"m-tool-only","type":"reasoning","text":"main agent","generatedAtUnixMs":7,
                       "toolCallId":"toolu_02"}),
                json!({"sourceRowId":4,"sessionId":"session","messageId":"m-empty","type":"reasoning","text":"a","generatedAtUnixMs":7}),
                json!({"sourceRowId":5,"sessionId":"session","messageId":"m-over","type":"reasoning","text":"b","generatedAtUnixMs":7}),
                json!({"sourceRowId":6,"sessionId":"session","messageId":"m-at-bound","type":"reasoning","text":"c","generatedAtUnixMs":7,
                       "toolCallId":at_bound,"agentType":"Plan"}),
            ]
        );
    }

    #[tokio::test]
    async fn text_with_agent_id_gets_the_subagent_cut_under_an_opaque_message_id() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut db = open(&dir.path().join("agent-trace.db")).await;
        let long_text = "a".repeat(LONG + 10);
        let cut = "a".repeat(LONG - 2);
        assert_eq!(encoded(&cut), LONG);
        let over_bound_agent = "g".repeat(ID_BOUND);
        let parts: [(&str, PartType, Metadata); 5] = [
            (
                "opaque-1",
                PartType::Text,
                (None, Some("agent-7"), Some("Explore")),
            ),
            (
                "opaque-2",
                PartType::Text,
                (None, Some(&over_bound_agent), None),
            ),
            (
                "opaque-3",
                PartType::Text,
                (None, Some(""), Some("Explore")),
            ),
            ("opaque-4", PartType::Text, (None, None, None)),
            (
                "opaque-5",
                PartType::Reasoning,
                (None, Some("agent-7"), None),
            ),
        ];
        for (message_id, part_type, metadata) in parts {
            write_part(&mut db, message_id, part_type, &long_text, metadata).await;
        }

        let exported: Vec<(String, usize, Option<String>)> =
            AgentTraceExportReader::new(&db, &NoopLogger)
                .read_parts_after(0, 100)
                .await
                .expect("read parts")
                .into_iter()
                .map(|row| (row.message_id, row.text.len(), row.agent_id))
                .collect();
        assert_eq!(
            exported,
            [
                ("opaque-1".to_owned(), cut.len(), Some("agent-7".to_owned())),
                ("opaque-2".to_owned(), cut.len(), None),
                ("opaque-3".to_owned(), long_text.len(), None),
                ("opaque-4".to_owned(), long_text.len(), None),
                (
                    "opaque-5".to_owned(),
                    long_text.len(),
                    Some("agent-7".to_owned())
                ),
            ]
        );
    }
}
