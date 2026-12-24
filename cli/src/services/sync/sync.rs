use std::cell::{Cell, RefCell};
use std::fmt;
use std::future::{poll_fn, Future};
use std::path::Path;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use chrono::{DateTime, SecondsFormat, Utc};

use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_export::{AgentTraceExportReader, AGENT_TRACE_EXPORT_BATCH_SIZE};
use crate::services::agent_trace_storage::{resolve_agent_trace_storage, AgentTraceStorageContext};
use crate::services::agent_trace_sync::control_plane::{
    AgentTraceCursors, AgentTraceIngestionBatchRequest, AgentTraceIngestionBatchResponse,
    AgentTraceIngestionStateRequest, AuthenticatedControlPlaneClient, ControlPlaneError,
    CredentialStore, IngestionStream,
};
use crate::services::agent_trace_sync::{
    sync_stream, AgentTraceExportRow, BatchAttemptOutcome, StreamSyncError,
};
use crate::services::auth;
use crate::services::config;
use crate::services::db::encryption_key::CredentialAccess;
use crate::services::error::{AuthPolicyConfigFile, AuthStorageFailure};
use crate::services::observability::traits::Logger;
use crate::services::sync::progress::ProgressReporter;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTraceSyncReport {
    pub repository_id: String,
    pub source_instance_id: String,
    pub streams: StreamSyncReports,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamSyncReports {
    pub messages: StreamSyncReport,
    pub parts: StreamSyncReport,
    pub agent_traces: StreamSyncReport,
    pub agent_observations: StreamSyncReport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamSyncReport {
    pub uploaded: usize,
    pub initial_cursor: i64,
    pub final_cursor: i64,
    pub batches: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncProgressEvent {
    Started {
        timestamp: String,
    },
    BatchAccepted {
        stream: &'static str,
        batch_rows: usize,
        uploaded: usize,
        cursor: i64,
    },
    StreamCompleted {
        stream: &'static str,
        uploaded: usize,
        cursor: i64,
        batches: usize,
    },
    Finished {
        timestamp: String,
    },
}

pub trait SyncProgressClock {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemSyncProgressClock;

impl SyncProgressClock for SystemSyncProgressClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

fn timestamp<C>(clock: &C) -> String
where
    C: SyncProgressClock,
{
    clock.now().to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

#[derive(Debug)]
pub enum TraceSyncError {
    Runtime(String),
    AuthDisabled(AuthPolicyConfigFile),
    ControlPlane(ControlPlaneError),
    Stream {
        stream: &'static str,
        source: StreamSyncError,
    },
}

impl fmt::Display for TraceSyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Runtime(reason) => write!(f, "{reason}"),
            Self::AuthDisabled(_) => write!(f, "auth.mode resolved to disabled"),
            Self::ControlPlane(error) => write!(f, "{error}"),
            Self::Stream { stream, source } => write!(f, "'{stream}' stream sync failed: {source}"),
        }
    }
}

impl std::error::Error for TraceSyncError {}

impl TraceSyncError {
    pub fn is_authentication_failure(&self) -> bool {
        match self {
            Self::Runtime(_) | Self::AuthDisabled(_) => false,
            Self::ControlPlane(error) => error.is_authentication_failure(),
            Self::Stream { source, .. } => source.is_authentication_failure(),
        }
    }

    pub fn storage_failure(&self) -> Option<AuthStorageFailure> {
        match self {
            Self::ControlPlane(error) => error.storage_failure(),
            Self::Stream { source, .. } => source.storage_failure(),
            Self::Runtime(_) | Self::AuthDisabled(_) => None,
        }
    }
}

pub async fn run_current_sync_with_progress_and_clock<L, S, C>(
    repo_root: &Path,
    logger: &L,
    progress: &mut S,
    clock: &C,
) -> Result<AgentTraceSyncReport, TraceSyncError>
where
    L: Logger,
    S: ProgressReporter<SyncProgressEvent>,
    C: SyncProgressClock,
{
    progress.report(SyncProgressEvent::Started {
        timestamp: timestamp(clock),
    });
    let result = run_current_sync_without_progress(repo_root, logger, progress).await;
    progress.report(SyncProgressEvent::Finished {
        timestamp: timestamp(clock),
    });
    result
}

async fn run_current_sync_without_progress<L, S>(
    repo_root: &Path,
    logger: &L,
    progress: &mut S,
) -> Result<AgentTraceSyncReport, TraceSyncError>
where
    L: Logger,
    S: ProgressReporter<SyncProgressEvent>,
{
    let auth_config = config::resolve_auth_runtime_config(repo_root)
        .map_err(|error| TraceSyncError::Runtime(format!("{error:#}")))?;
    if let Some(file) = auth_config.access_policy.auth_disabled_config_file() {
        return Err(TraceSyncError::AuthDisabled(file));
    }
    let storage_config = config::resolve_agent_trace_storage_runtime_config(repo_root)
        .map_err(|error| TraceSyncError::Runtime(format!("{error:#}")))?;
    let context = AgentTraceStorageContext {
        repository_root: repo_root,
        explicit_repository_id: storage_config.repository_id.as_deref(),
        repository_remote: &storage_config.repository_remote,
    };
    let storage = resolve_agent_trace_storage(&context)
        .await
        .map_err(|error| TraceSyncError::Runtime(format!("{error:#}")))?;
    let client = AuthenticatedControlPlaneClient::new(
        reqwest::Client::new(),
        auth_config.control_plane_base_url.value.unwrap_or_default(),
        auth::WORKOS_DEFAULT_BASE_URL,
        auth_config.workos_client_id.value.unwrap_or_default(),
        CredentialAccess::NonInteractive,
    );

    let result = run_sync_against_without_progress(
        &storage.metadata.repository_id,
        &storage.metadata.source_instance_id,
        &storage.db,
        logger,
        &client,
        progress,
    )
    .await;
    client.wait_for_pending_refresh().await;
    result
}

async fn run_sync_against_without_progress<L, S>(
    repository_id: &str,
    source_instance_id: &str,
    db: &RepositoryAgentTraceDb,
    logger: &L,
    client: &AuthenticatedControlPlaneClient,
    progress: &mut S,
) -> Result<AgentTraceSyncReport, TraceSyncError>
where
    L: Logger,
    S: ProgressReporter<SyncProgressEvent>,
{
    let reader = AgentTraceExportReader::new(db, logger);

    run_sync_async(repository_id, source_instance_id, &reader, client, progress).await
}

async fn run_sync_async<'a, L, S, K>(
    repository_id: &'a str,
    source_instance_id: &'a str,
    reader: &'a AgentTraceExportReader<'a, L>,
    client: &'a AuthenticatedControlPlaneClient<K>,
    progress: &'a mut S,
) -> Result<AgentTraceSyncReport, TraceSyncError>
where
    L: Logger,
    S: ProgressReporter<SyncProgressEvent> + 'a,
    K: CredentialStore,
{
    let state_request = AgentTraceIngestionStateRequest {
        repository_id: repository_id.to_string(),
        source_instance_id: source_instance_id.to_string(),
    };
    let state = client
        .ingestion_state(&state_request)
        .await
        .map_err(TraceSyncError::ControlPlane)?;
    let progress = Rc::new(RefCell::new(progress));
    let terminated = Cell::new(false);

    let (messages, parts, agent_traces, agent_observations) = Box::pin(join_four_to_completion(
        sync_one_stream(
            client,
            repository_id,
            source_instance_id,
            IngestionStream::Messages,
            state.cursors.messages,
            "messages",
            async |cursor, limit| reader.read_messages_after(cursor, limit).await,
            async |request| client.ingest_messages(&request).await,
            Rc::clone(&progress),
            &terminated,
        ),
        sync_one_stream(
            client,
            repository_id,
            source_instance_id,
            IngestionStream::Parts,
            state.cursors.parts,
            "parts",
            async |cursor, limit| reader.read_parts_after(cursor, limit).await,
            async |request| client.ingest_parts(&request).await,
            Rc::clone(&progress),
            &terminated,
        ),
        sync_one_stream(
            client,
            repository_id,
            source_instance_id,
            IngestionStream::AgentTraces,
            state.cursors.agent_traces,
            "agent_traces",
            async |cursor, limit| reader.read_agent_traces_after(cursor, limit).await,
            async |request| client.ingest_agent_traces(&request).await,
            Rc::clone(&progress),
            &terminated,
        ),
        sync_one_stream(
            client,
            repository_id,
            source_instance_id,
            IngestionStream::AgentObservations,
            state.cursors.agent_observations,
            "agent_observations",
            async |cursor, limit| reader.read_agent_observations_after(cursor, limit).await,
            async |request| client.ingest_agent_observations(&request).await,
            Rc::clone(&progress),
            &terminated,
        ),
    ))
    .await?;

    Ok(AgentTraceSyncReport {
        repository_id: repository_id.to_string(),
        source_instance_id: source_instance_id.to_string(),
        streams: StreamSyncReports {
            messages,
            parts,
            agent_traces,
            agent_observations,
        },
    })
}

async fn join_four_to_completion<A, B, C, D, OA, OB, OC, OD, E>(
    a: A,
    b: B,
    c: C,
    d: D,
) -> Result<(OA, OB, OC, OD), E>
where
    A: Future<Output = Result<OA, E>>,
    B: Future<Output = Result<OB, E>>,
    C: Future<Output = Result<OC, E>>,
    D: Future<Output = Result<OD, E>>,
{
    let mut a = Box::pin(a);
    let mut b = Box::pin(b);
    let mut c = Box::pin(c);
    let mut d = Box::pin(d);
    let mut a_state = JoinSlot::Running;
    let mut b_state = JoinSlot::Running;
    let mut c_state = JoinSlot::Running;
    let mut d_state = JoinSlot::Running;
    let mut first_error = None;

    poll_fn(|context| {
        a_state.poll(a.as_mut(), context, &mut first_error);
        b_state.poll(b.as_mut(), context, &mut first_error);
        c_state.poll(c.as_mut(), context, &mut first_error);
        d_state.poll(d.as_mut(), context, &mut first_error);

        if !(a_state.is_done() && b_state.is_done() && c_state.is_done() && d_state.is_done()) {
            return Poll::Pending;
        }
        if let Some(error) = first_error.take() {
            return Poll::Ready(Err(error));
        }
        Poll::Ready(Ok((
            a_state.take_output(),
            b_state.take_output(),
            c_state.take_output(),
            d_state.take_output(),
        )))
    })
    .await
}

enum JoinSlot<O> {
    Running,
    Succeeded(O),
    Failed,
    Taken,
}

impl<O> JoinSlot<O> {
    fn poll<F, E>(
        &mut self,
        future: Pin<&mut F>,
        context: &mut Context<'_>,
        first_error: &mut Option<E>,
    ) where
        F: Future<Output = Result<O, E>>,
    {
        if !matches!(self, Self::Running) {
            return;
        }
        match future.poll(context) {
            Poll::Pending => {}
            Poll::Ready(Ok(output)) => *self = Self::Succeeded(output),
            Poll::Ready(Err(error)) => {
                if first_error.is_none() {
                    *first_error = Some(error);
                }
                *self = Self::Failed;
            }
        }
    }

    fn is_done(&self) -> bool {
        !matches!(self, Self::Running)
    }

    fn take_output(&mut self) -> O {
        match std::mem::replace(self, Self::Taken) {
            Self::Succeeded(output) => output,
            _ => unreachable!("join output is taken only after every future succeeded"),
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn sync_one_stream<'a, T, ReadFn, IngestFn, S, K>(
    client: &'a AuthenticatedControlPlaneClient<K>,
    repository_id: &'a str,
    source_instance_id: &'a str,
    stream: IngestionStream,
    initial_cursor: i64,
    stream_label: &'static str,
    mut read_after: ReadFn,
    mut ingest: IngestFn,
    progress: Rc<RefCell<&'a mut S>>,
    terminated: &'a Cell<bool>,
) -> Result<StreamSyncReport, TraceSyncError>
where
    T: AgentTraceExportRow + Clone + 'a,
    S: ProgressReporter<SyncProgressEvent> + 'a,
    K: CredentialStore,
    ReadFn: std::ops::AsyncFnMut(i64, usize) -> anyhow::Result<Vec<T>> + 'a,
    IngestFn: std::ops::AsyncFnMut(
            AgentTraceIngestionBatchRequest<T>,
        ) -> Result<AgentTraceIngestionBatchResponse, ControlPlaneError>
        + 'a,
{
    let uploaded = Rc::new(RefCell::new(0usize));

    let outcome = sync_stream(
        initial_cursor,
        AGENT_TRACE_EXPORT_BATCH_SIZE,
        async |cursor, limit| {
            if terminated.get() {
                return Ok(Vec::new());
            }
            let rows = read_after(cursor, limit).await;
            if terminated.get() {
                return Ok(Vec::new());
            }
            rows.map_err(|error| StreamSyncError::Read(format!("{error:#}")))
        },
        async |cursor, rows: &[T]| {
            let uploaded = Rc::clone(&uploaded);
            let row_count = rows.len();
            let last_row_id = rows
                .last()
                .expect("rows checked non-empty above")
                .source_row_id();
            let request = AgentTraceIngestionBatchRequest {
                repository_id: repository_id.to_string(),
                source_instance_id: source_instance_id.to_string(),
                stream,
                expected_cursor: cursor,
                rows: rows.to_vec(),
            };
            let ingest_future = ingest(request);
            let progress = Rc::clone(&progress);
            async move {
                match ingest_future.await {
                    Ok(response) => {
                        if response.accepted == row_count && response.cursor == last_row_id {
                            *uploaded.borrow_mut() += row_count;
                            progress
                                .borrow_mut()
                                .report(SyncProgressEvent::BatchAccepted {
                                    stream: stream_label,
                                    batch_rows: row_count,
                                    uploaded: *uploaded.borrow(),
                                    cursor: response.cursor,
                                });
                        }
                        BatchAttemptOutcome::Accepted {
                            accepted: response.accepted,
                            cursor: response.cursor,
                        }
                    }
                    Err(ControlPlaneError::Conflict(_)) => BatchAttemptOutcome::Conflict,
                    Err(error) if is_stream_terminal(&error) => {
                        BatchAttemptOutcome::Terminal(error)
                    }
                    Err(_) => BatchAttemptOutcome::Ambiguous,
                }
            }
            .await
        },
        async || {
            let state_request = AgentTraceIngestionStateRequest {
                repository_id: repository_id.to_string(),
                source_instance_id: source_instance_id.to_string(),
            };
            async move {
                let response = client
                    .ingestion_state(&state_request)
                    .await
                    .map_err(StreamSyncError::Refresh)?;
                Ok(cursor_for_stream(&response.cursors, stream))
            }
            .await
        },
    )
    .await
    .map_err(|source| {
        terminated.set(true);
        TraceSyncError::Stream {
            stream: stream_label,
            source,
        }
    })?;

    if !terminated.get() {
        progress
            .borrow_mut()
            .report(SyncProgressEvent::StreamCompleted {
                stream: stream_label,
                uploaded: outcome.uploaded,
                cursor: outcome.final_cursor,
                batches: outcome.batches,
            });
    }

    Ok(StreamSyncReport {
        uploaded: outcome.uploaded,
        initial_cursor: outcome.initial_cursor,
        final_cursor: outcome.final_cursor,
        batches: outcome.batches,
    })
}

fn is_stream_terminal(error: &ControlPlaneError) -> bool {
    matches!(
        error,
        ControlPlaneError::MissingCredentials
            | ControlPlaneError::AuthenticationFailed(_)
            | ControlPlaneError::BadRequest(_)
            | ControlPlaneError::Forbidden(_)
            | ControlPlaneError::Storage(..)
            | ControlPlaneError::Protocol { .. }
    )
}

fn cursor_for_stream(cursors: &AgentTraceCursors, stream: IngestionStream) -> i64 {
    match stream {
        IngestionStream::Messages => cursors.messages,
        IngestionStream::Parts => cursors.parts,
        IngestionStream::AgentTraces => cursors.agent_traces,
        IngestionStream::AgentObservations => cursors.agent_observations,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, VecDeque};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use serde_json::{json, Value};
    use tokio::sync::{oneshot, Notify};

    use super::{join_four_to_completion, sync_one_stream, StreamSyncReport, TraceSyncError};
    use crate::services::agent_trace_db::MessageRole;
    use crate::services::agent_trace_export::{
        AgentTraceAgentObservationExportRow, AgentTraceMessageExportRow,
    };
    use crate::services::agent_trace_sync::control_plane::{
        AgentTraceIngestionBatchRequest, AgentTraceIngestionBatchResponse,
        AuthenticatedControlPlaneClient, ControlPlaneError, CredentialStore, IngestionStream,
    };
    use crate::services::agent_trace_sync::StreamSyncError;
    use crate::services::auth::TokenResponse;
    use crate::services::db::encryption_key::CredentialAccess;

    use crate::services::sync::progress::NoopProgressReporter;
    use crate::services::token_storage::StoredTokens;

    const NOT_COMPLETED_PROBE: Duration = Duration::from_millis(50);
    const BACKLOG_ROWS: i64 = 5;
    const TEST_BATCH_TIMEOUT: Duration = Duration::from_millis(500);
    const TEST_DEADLINE: Duration = Duration::from_secs(10);
    const STALL_SAFETY_BOUND: Duration = Duration::from_secs(10);

    fn idle<E>() -> std::future::Ready<Result<(), E>> {
        std::future::ready(Ok(()))
    }

    #[tokio::test]
    async fn sibling_failure_does_not_cancel_in_flight_credential_save() {
        let (save_started_tx, save_started_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let failing_finished = Rc::new(Cell::new(false));
        let save_completed = Rc::new(Cell::new(false));
        let succeeding_finished = Rc::new(Cell::new(false));

        let failing = {
            let failing_finished = Rc::clone(&failing_finished);
            async move {
                save_started_rx.await.expect("save start signal");
                failing_finished.set(true);
                Err::<(), _>("parts stream failed")
            }
        };
        let saving = {
            let save_completed = Rc::clone(&save_completed);
            async move {
                save_started_tx.send(()).expect("signal save start");
                release_rx.await.expect("save release signal");
                save_completed.set(true);
                Ok("messages report")
            }
        };
        let succeeding = {
            let succeeding_finished = Rc::clone(&succeeding_finished);
            async move {
                succeeding_finished.set(true);
                Ok("agent_traces report")
            }
        };

        let mut join = std::pin::pin!(join_four_to_completion(failing, saving, succeeding, idle()));

        let probe = tokio::time::timeout(NOT_COMPLETED_PROBE, join.as_mut()).await;
        assert!(
            probe.is_err(),
            "join completed before the in-flight save finished"
        );
        assert!(failing_finished.get());
        assert!(!save_completed.get());

        release_tx.send(()).expect("release save");
        let result = join.await;

        assert_eq!(result, Err("parts stream failed"));
        assert!(save_completed.get());
        assert!(succeeding_finished.get());
    }

    fn message_row(source_row_id: i64) -> AgentTraceMessageExportRow {
        AgentTraceMessageExportRow {
            source_row_id,
            session_id: "session".to_string(),
            message_id: format!("message-{source_row_id}"),
            role: MessageRole::User,
            generated_at_unix_ms: source_row_id,
        }
    }

    fn observation_row(source_row_id: i64) -> AgentTraceAgentObservationExportRow {
        AgentTraceAgentObservationExportRow {
            source_row_id,
            observation_id: format!("observation-{source_row_id}"),
            session_id: "session".to_string(),
            agent_id: None,
            harness: "claude".to_string(),
            observed_at_ms: source_row_id,
            payload: r#"{"type":"claude_session_start","model_id":"claude/claude-opus-5-5","source":"startup"}"#
                .to_string(),
        }
    }

    fn observation_backlog_after(
        cursor: i64,
        rows: i64,
    ) -> Vec<AgentTraceAgentObservationExportRow> {
        (cursor < rows)
            .then(|| observation_row(cursor + 1))
            .into_iter()
            .collect()
    }

    #[tokio::test]
    async fn terminal_stream_failure_discards_sibling_rows_read_after_termination() {
        let client = AuthenticatedControlPlaneClient::new(
            reqwest::Client::builder()
                .tls_certs_only(Vec::new())
                .build()
                .expect("test http client"),
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
            "client",
            CredentialAccess::NonInteractive,
        );
        let mut reporter = NoopProgressReporter;
        let progress = Rc::new(RefCell::new(&mut reporter));
        let terminated = Cell::new(false);
        let sibling_read_started = Cell::new(false);
        let sibling_ingests = Cell::new(0usize);

        let failing = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::Messages,
            0,
            "messages",
            async |cursor, _limit| Ok(vec![message_row(cursor + 1)]),
            async |_request| {
                while !sibling_read_started.get() {
                    tokio::task::yield_now().await;
                }
                Err(ControlPlaneError::Forbidden("denied".to_string()))
            },
            Rc::clone(&progress),
            &terminated,
        );
        let sibling = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::Parts,
            0,
            "parts",
            async |cursor, _limit| {
                sibling_read_started.set(true);
                while !terminated.get() {
                    tokio::task::yield_now().await;
                }
                Ok(backlog_after(cursor, BACKLOG_ROWS))
            },
            async |request| {
                sibling_ingests.set(sibling_ingests.get() + 1);
                Ok(AgentTraceIngestionBatchResponse {
                    accepted: request.rows.len(),
                    cursor: request.rows[0].source_row_id,
                })
            },
            Rc::clone(&progress),
            &terminated,
        );
        let result = tokio::time::timeout(
            TEST_DEADLINE,
            join_four_to_completion(failing, sibling, idle(), idle()),
        )
        .await
        .expect("sync finishes within the test deadline");

        assert!(matches!(
            result,
            Err(TraceSyncError::Stream {
                stream: "messages",
                source: StreamSyncError::Terminal(ControlPlaneError::Forbidden(_)),
            })
        ));
        assert!(terminated.get());
        assert_eq!(sibling_ingests.get(), 0);
    }

    fn unreachable_client() -> AuthenticatedControlPlaneClient {
        AuthenticatedControlPlaneClient::new(
            reqwest::Client::builder()
                .tls_certs_only(Vec::new())
                .build()
                .expect("test http client"),
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
            "client",
            CredentialAccess::NonInteractive,
        )
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn first_terminal_error_wins_when_sibling_also_fails_and_backlogged_streams_stop() {
        let client = unreachable_client();
        let mut reporter = NoopProgressReporter;
        let progress = Rc::new(RefCell::new(&mut reporter));
        let terminated = Cell::new(false);
        let in_flight = Cell::new(0usize);
        let second_reads = Cell::new(0usize);
        let second_ingests = Cell::new(0usize);
        let third_reads = Cell::new(0usize);
        let third_ingests = Cell::new(0usize);
        let fourth_reads = Cell::new(0usize);
        let fourth_ingests = Cell::new(0usize);

        let failing = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::Messages,
            0,
            "messages",
            async |cursor, _limit| Ok(vec![message_row(cursor + 1)]),
            async |_request| {
                while in_flight.get() < 3 {
                    tokio::task::yield_now().await;
                }
                Err(ControlPlaneError::Forbidden("denied".to_string()))
            },
            Rc::clone(&progress),
            &terminated,
        );
        let second_failing = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::Parts,
            0,
            "parts",
            async |cursor, _limit| {
                second_reads.set(second_reads.get() + 1);
                Ok((cursor < BACKLOG_ROWS)
                    .then(|| message_row(cursor + 1))
                    .into_iter()
                    .collect())
            },
            async |_request| {
                second_ingests.set(second_ingests.get() + 1);
                in_flight.set(in_flight.get() + 1);
                while !terminated.get() {
                    tokio::task::yield_now().await;
                }
                Err(ControlPlaneError::AuthenticationFailed(
                    "expired".to_string(),
                ))
            },
            Rc::clone(&progress),
            &terminated,
        );
        let backlogged = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::AgentTraces,
            0,
            "agent_traces",
            async |cursor, _limit| {
                third_reads.set(third_reads.get() + 1);
                Ok((cursor < BACKLOG_ROWS)
                    .then(|| message_row(cursor + 1))
                    .into_iter()
                    .collect())
            },
            async |request| {
                third_ingests.set(third_ingests.get() + 1);
                in_flight.set(in_flight.get() + 1);
                while !terminated.get() {
                    tokio::task::yield_now().await;
                }
                Ok(AgentTraceIngestionBatchResponse {
                    accepted: request.rows.len(),
                    cursor: request.rows[0].source_row_id,
                })
            },
            Rc::clone(&progress),
            &terminated,
        );

        let backlogged_observations = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::AgentObservations,
            0,
            "agent_observations",
            async |cursor, _limit| {
                fourth_reads.set(fourth_reads.get() + 1);
                Ok(observation_backlog_after(cursor, BACKLOG_ROWS))
            },
            async |request| {
                fourth_ingests.set(fourth_ingests.get() + 1);
                in_flight.set(in_flight.get() + 1);
                while !terminated.get() {
                    tokio::task::yield_now().await;
                }
                Ok(AgentTraceIngestionBatchResponse {
                    accepted: request.rows.len(),
                    cursor: request.rows[0].source_row_id,
                })
            },
            Rc::clone(&progress),
            &terminated,
        );

        let result =
            join_four_to_completion(failing, second_failing, backlogged, backlogged_observations)
                .await;

        assert!(matches!(
            result,
            Err(TraceSyncError::Stream {
                stream: "messages",
                source: StreamSyncError::Terminal(ControlPlaneError::Forbidden(_)),
            })
        ));
        assert_eq!(second_reads.get(), 1);
        assert_eq!(second_ingests.get(), 1);
        assert_eq!(third_reads.get(), 1);
        assert_eq!(third_ingests.get(), 1);
        assert_eq!(fourth_reads.get(), 1);
        assert_eq!(fourth_ingests.get(), 1);
    }

    #[tokio::test]
    async fn agent_observations_terminal_failure_stops_sibling_streams() {
        let client = unreachable_client();
        let mut reporter = NoopProgressReporter;
        let progress = Rc::new(RefCell::new(&mut reporter));
        let terminated = Cell::new(false);
        let sibling_read_started = Cell::new(false);
        let sibling_ingests = Cell::new(0usize);

        let sibling = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::Messages,
            0,
            "messages",
            async |cursor, _limit| {
                sibling_read_started.set(true);
                while !terminated.get() {
                    tokio::task::yield_now().await;
                }
                Ok(backlog_after(cursor, BACKLOG_ROWS))
            },
            async |request| {
                sibling_ingests.set(sibling_ingests.get() + 1);
                Ok(AgentTraceIngestionBatchResponse {
                    accepted: request.rows.len(),
                    cursor: request.rows[0].source_row_id,
                })
            },
            Rc::clone(&progress),
            &terminated,
        );
        let failing = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::AgentObservations,
            0,
            "agent_observations",
            async |cursor, _limit| Ok(observation_backlog_after(cursor, BACKLOG_ROWS)),
            async |_request| {
                while !sibling_read_started.get() {
                    tokio::task::yield_now().await;
                }
                Err(ControlPlaneError::Forbidden("denied".to_string()))
            },
            Rc::clone(&progress),
            &terminated,
        );

        let result = tokio::time::timeout(
            TEST_DEADLINE,
            join_four_to_completion(sibling, idle(), idle(), failing),
        )
        .await
        .expect("sync finishes within the test deadline");

        assert!(matches!(
            result,
            Err(TraceSyncError::Stream {
                stream: "agent_observations",
                source: StreamSyncError::Terminal(ControlPlaneError::Forbidden(_)),
            })
        ));
        assert!(terminated.get());
        assert_eq!(sibling_ingests.get(), 0);
    }

    struct CountingEmptyCredentialStore {
        loads: Arc<AtomicUsize>,
    }

    impl CredentialStore for CountingEmptyCredentialStore {
        async fn load(&self) -> Result<Option<StoredTokens>, ControlPlaneError> {
            self.loads.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }

        async fn save(&self, _token: &TokenResponse) -> Result<StoredTokens, ControlPlaneError> {
            unreachable!("no refresh token is ever loaded")
        }
    }

    #[tokio::test]
    async fn ambiguous_sibling_batch_after_termination_keeps_first_error_after_one_state_attempt() {
        let loads = Arc::new(AtomicUsize::new(0));
        let client = AuthenticatedControlPlaneClient::with_credential_store(
            reqwest::Client::builder()
                .tls_certs_only(Vec::new())
                .build()
                .expect("test http client"),
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
            "client",
            CountingEmptyCredentialStore {
                loads: Arc::clone(&loads),
            },
        );
        let mut reporter = NoopProgressReporter;
        let progress = Rc::new(RefCell::new(&mut reporter));
        let terminated = Cell::new(false);
        let sibling_ingest_started = Cell::new(false);
        let sibling_reads = Cell::new(0usize);
        let sibling_ingests = Cell::new(0usize);

        let failing = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::Messages,
            0,
            "messages",
            async |cursor, _limit| Ok(vec![message_row(cursor + 1)]),
            async |_request| {
                while !sibling_ingest_started.get() {
                    tokio::task::yield_now().await;
                }
                Err(ControlPlaneError::Forbidden("denied".to_string()))
            },
            Rc::clone(&progress),
            &terminated,
        );
        let sibling = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::Parts,
            0,
            "parts",
            async |cursor, _limit| {
                sibling_reads.set(sibling_reads.get() + 1);
                Ok((cursor < BACKLOG_ROWS)
                    .then(|| message_row(cursor + 1))
                    .into_iter()
                    .collect())
            },
            async |_request| {
                sibling_ingests.set(sibling_ingests.get() + 1);
                sibling_ingest_started.set(true);
                while !terminated.get() {
                    tokio::task::yield_now().await;
                }
                Err::<AgentTraceIngestionBatchResponse, _>(ControlPlaneError::ServerError(
                    "unavailable".to_string(),
                ))
            },
            Rc::clone(&progress),
            &terminated,
        );
        let result = join_four_to_completion(failing, sibling, idle(), idle()).await;

        assert!(matches!(
            result,
            Err(TraceSyncError::Stream {
                stream: "messages",
                source: StreamSyncError::Terminal(ControlPlaneError::Forbidden(_)),
            })
        ));
        assert_eq!(sibling_reads.get(), 1);
        assert_eq!(sibling_ingests.get(), 1);
        assert_eq!(loads.load(Ordering::SeqCst), 1);
    }

    struct FixedCredentialStore;

    impl CredentialStore for FixedCredentialStore {
        async fn load(&self) -> Result<Option<StoredTokens>, ControlPlaneError> {
            Ok(Some(StoredTokens {
                access_token: "access".to_string(),
                token_type: "Bearer".to_string(),
                expires_in: 3600,
                refresh_token: "refresh".to_string(),
                scope: None,
                stored_at_unix_seconds: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("clock after epoch")
                    .as_secs(),
            }))
        }

        async fn save(&self, _token: &TokenResponse) -> Result<StoredTokens, ControlPlaneError> {
            unreachable!("fixed credentials never refresh")
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum BatchReply {
        Accept,
        Conflict,
        Stall,
        CommitThenStall,
        HeadersThenStall,
    }

    #[derive(Default)]
    struct ScriptedShared {
        script: Mutex<VecDeque<BatchReply>>,
        committed: Mutex<HashMap<String, i64>>,
        batch_requests: Mutex<Vec<(String, i64)>>,
        state_requests: AtomicUsize,
        batch_stalled: Notify,
    }

    struct ScriptedControlPlane {
        base_url: String,
        shared: Arc<ScriptedShared>,
    }

    impl ScriptedControlPlane {
        fn start(script: &[BatchReply]) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted control plane");
            let base_url = format!("http://{}", listener.local_addr().expect("server addr"));
            let shared = Arc::new(ScriptedShared {
                script: Mutex::new(script.iter().copied().collect()),
                ..ScriptedShared::default()
            });
            let thread_shared = Arc::clone(&shared);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else {
                        continue;
                    };
                    let shared = Arc::clone(&thread_shared);
                    thread::spawn(move || shared.handle(stream));
                }
            });
            Self { base_url, shared }
        }

        fn client(&self) -> AuthenticatedControlPlaneClient<FixedCredentialStore> {
            AuthenticatedControlPlaneClient::with_credential_store(
                reqwest::Client::builder()
                    .tls_certs_only(Vec::new())
                    .build()
                    .expect("test http client"),
                self.base_url.clone(),
                "http://127.0.0.1:1",
                "client",
                FixedCredentialStore,
            )
            .with_batch_timeout(TEST_BATCH_TIMEOUT)
        }

        fn expected_cursors(&self, stream: &str) -> Vec<i64> {
            self.shared
                .batch_requests
                .lock()
                .expect("batch requests lock")
                .iter()
                .filter(|(name, _)| name == stream)
                .map(|(_, cursor)| *cursor)
                .collect()
        }

        fn state_requests(&self) -> usize {
            self.shared.state_requests.load(Ordering::SeqCst)
        }
    }

    impl ScriptedShared {
        fn handle(&self, mut stream: TcpStream) {
            let Some((path, body)) = read_scripted_request(&stream) else {
                return;
            };

            if path.ends_with("/state") {
                self.state_requests.fetch_add(1, Ordering::SeqCst);
                let payload = {
                    let committed = self.committed.lock().expect("committed lock");
                    let cursor = |name: &str| committed.get(name).copied().unwrap_or(0);
                    json!({"cursors": {
                        "messages": cursor("messages"),
                        "parts": cursor("parts"),
                        "diffTraces": 0,
                        "agentTraces": cursor("agent_traces"),
                        "agentObservations": cursor("agent_observations"),
                    }})
                };
                write_scripted_response(&mut stream, 200, &payload);
                return;
            }

            let stream_name = body["stream"].as_str().unwrap_or_default().to_string();
            let rows = body["rows"].as_array().cloned().unwrap_or_default();
            let last_row_id = rows
                .last()
                .and_then(|row| row["sourceRowId"].as_i64())
                .unwrap_or(0);
            self.batch_requests
                .lock()
                .expect("batch requests lock")
                .push((
                    stream_name.clone(),
                    body["expectedCursor"].as_i64().unwrap_or(i64::MIN),
                ));
            let reply = self.script.lock().expect("script lock").pop_front();

            match reply {
                Some(BatchReply::Accept) => {
                    self.commit(&stream_name, last_row_id);
                    write_scripted_response(
                        &mut stream,
                        200,
                        &json!({"accepted": rows.len(), "cursor": last_row_id}),
                    );
                }
                Some(BatchReply::Conflict) => {
                    write_scripted_response(&mut stream, 409, &json!({"error": "cursor mismatch"}));
                }
                Some(BatchReply::Stall) => self.stall(stream),
                Some(BatchReply::CommitThenStall) => {
                    self.commit(&stream_name, last_row_id);
                    self.stall(stream);
                }
                Some(BatchReply::HeadersThenStall) => {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 64\r\n\r\n{",
                    );
                    let _ = stream.flush();
                    self.stall(stream);
                }
                None => write_scripted_response(
                    &mut stream,
                    500,
                    &json!({"error": "no scripted batch reply"}),
                ),
            }
        }

        fn commit(&self, stream: &str, cursor: i64) {
            self.committed
                .lock()
                .expect("committed lock")
                .insert(stream.to_string(), cursor);
        }

        fn stall(&self, mut stream: TcpStream) {
            self.batch_stalled.notify_one();
            let _ = stream.set_read_timeout(Some(STALL_SAFETY_BOUND));
            let mut buffer = [0u8; 64];
            while matches!(stream.read(&mut buffer), Ok(read) if read > 0) {}
        }
    }

    fn read_scripted_request(stream: &TcpStream) -> Option<(String, Value)> {
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut request_line = String::new();
        reader.read_line(&mut request_line).ok()?;
        let path = request_line.split_whitespace().nth(1)?.to_string();
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0u8; content_length];
        reader.read_exact(&mut body).ok()?;
        Some((path, serde_json::from_slice(&body).unwrap_or(Value::Null)))
    }

    fn write_scripted_response(stream: &mut TcpStream, status: u16, payload: &Value) {
        let payload = payload.to_string();
        let reason = match status {
            200 => "OK",
            409 => "Conflict",
            _ => "Internal Server Error",
        };
        let response = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    }

    fn backlog_after(cursor: i64, rows: i64) -> Vec<AgentTraceMessageExportRow> {
        (cursor < rows)
            .then(|| message_row(cursor + 1))
            .into_iter()
            .collect()
    }

    async fn ingest_single_message(
        client: &AuthenticatedControlPlaneClient<FixedCredentialStore>,
    ) -> Result<AgentTraceIngestionBatchResponse, ControlPlaneError> {
        let request = AgentTraceIngestionBatchRequest {
            repository_id: "repo".to_string(),
            source_instance_id: "source".to_string(),
            stream: IngestionStream::Messages,
            expected_cursor: 0,
            rows: vec![message_row(1)],
        };
        tokio::time::timeout(TEST_DEADLINE, client.ingest_messages(&request))
            .await
            .expect("batch request finishes within the test deadline")
    }

    async fn sync_messages_backlog(
        client: &AuthenticatedControlPlaneClient<FixedCredentialStore>,
        rows: i64,
    ) -> Result<StreamSyncReport, TraceSyncError> {
        let mut reporter = NoopProgressReporter;
        let terminated = Cell::new(false);
        let sync = sync_one_stream(
            client,
            "repo",
            "source",
            IngestionStream::Messages,
            0,
            "messages",
            async |cursor, _limit| Ok(backlog_after(cursor, rows)),
            async |request| client.ingest_messages(&request).await,
            Rc::new(RefCell::new(&mut reporter)),
            &terminated,
        );
        tokio::time::timeout(TEST_DEADLINE, sync)
            .await
            .expect("sync finishes within the test deadline")
    }

    #[tokio::test]
    async fn stalled_batch_request_times_out_as_transport_error() {
        let server = ScriptedControlPlane::start(&[BatchReply::Stall]);

        let error = ingest_single_message(&server.client())
            .await
            .expect_err("stalled batch times out");

        assert!(
            matches!(error, ControlPlaneError::Transport(_)),
            "{error:?}"
        );
        assert_eq!(server.expected_cursors("messages"), [0]);
    }

    #[tokio::test]
    async fn stalled_batch_response_body_times_out_as_transport_error() {
        let server = ScriptedControlPlane::start(&[BatchReply::HeadersThenStall]);

        let error = ingest_single_message(&server.client())
            .await
            .expect_err("stalled batch body times out");

        assert!(
            matches!(error, ControlPlaneError::Transport(_)),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn timed_out_batch_committed_by_server_reconciles_without_resending() {
        let server = ScriptedControlPlane::start(&[BatchReply::CommitThenStall]);

        let report = sync_messages_backlog(&server.client(), 1)
            .await
            .expect("sync converges from /state");

        assert_eq!(report.final_cursor, 1);
        assert_eq!(report.uploaded, 0);
        assert_eq!(report.batches, 0);
        assert_eq!(server.expected_cursors("messages"), [0]);
        assert_eq!(server.state_requests(), 1);
    }

    #[tokio::test]
    async fn timed_out_batch_not_committed_by_server_is_retried() {
        let server = ScriptedControlPlane::start(&[BatchReply::Stall, BatchReply::Accept]);

        let report = sync_messages_backlog(&server.client(), 1)
            .await
            .expect("sync converges after retry");

        assert_eq!(report.final_cursor, 1);
        assert_eq!(report.uploaded, 1);
        assert_eq!(report.batches, 1);
        assert_eq!(server.expected_cursors("messages"), [0, 0]);
        assert_eq!(server.state_requests(), 1);
    }

    #[tokio::test]
    async fn agent_observations_conflict_reconciles_only_the_agent_observations_cursor() {
        let server = ScriptedControlPlane::start(&[BatchReply::Conflict, BatchReply::Accept]);
        server.shared.commit("messages", 7);
        server.shared.commit("parts", 5);
        server.shared.commit("agent_traces", 3);
        server.shared.commit("agent_observations", 1);
        let client = server.client();
        let mut reporter = NoopProgressReporter;
        let terminated = Cell::new(false);

        let sync = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::AgentObservations,
            0,
            "agent_observations",
            async |cursor, _limit| Ok(observation_backlog_after(cursor, 2)),
            async |request| client.ingest_agent_observations(&request).await,
            Rc::new(RefCell::new(&mut reporter)),
            &terminated,
        );
        let report = tokio::time::timeout(TEST_DEADLINE, sync)
            .await
            .expect("sync finishes within the test deadline")
            .expect("sync converges after reconciliation");

        assert_eq!(server.expected_cursors("agent_observations"), [0, 1]);
        assert_eq!(report.initial_cursor, 0);
        assert_eq!(report.final_cursor, 2);
        assert_eq!(report.uploaded, 1);
        assert_eq!(report.batches, 1);
        assert_eq!(server.state_requests(), 1);
    }

    #[tokio::test]
    async fn terminal_failure_is_reported_after_sibling_batch_times_out() {
        let server = ScriptedControlPlane::start(&[BatchReply::Stall]);
        let client = server.client();
        let mut reporter = NoopProgressReporter;
        let progress = Rc::new(RefCell::new(&mut reporter));
        let terminated = Cell::new(false);
        let sibling_reads = Cell::new(0usize);

        let failing = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::Messages,
            0,
            "messages",
            async |cursor, _limit| Ok(vec![message_row(cursor + 1)]),
            async |_request| {
                server.shared.batch_stalled.notified().await;
                Err(ControlPlaneError::Forbidden("denied".to_string()))
            },
            Rc::clone(&progress),
            &terminated,
        );
        let stalled = sync_one_stream(
            &client,
            "repo",
            "source",
            IngestionStream::Parts,
            0,
            "parts",
            async |cursor, _limit| {
                sibling_reads.set(sibling_reads.get() + 1);
                Ok(backlog_after(cursor, BACKLOG_ROWS))
            },
            async |request| client.ingest_messages(&request).await,
            Rc::clone(&progress),
            &terminated,
        );
        let result = tokio::time::timeout(
            TEST_DEADLINE,
            join_four_to_completion(failing, stalled, idle(), idle()),
        )
        .await
        .expect("sync finishes within the test deadline");

        assert!(matches!(
            result,
            Err(TraceSyncError::Stream {
                stream: "messages",
                source: StreamSyncError::Terminal(ControlPlaneError::Forbidden(_)),
            })
        ));
        assert_eq!(sibling_reads.get(), 1);
        assert_eq!(server.expected_cursors("parts"), [0]);
        assert_eq!(server.state_requests(), 1);
    }
}

#[cfg(test)]
mod contract_tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde_json::{json, Value};

    use super::run_sync_async;
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::agent_trace_db::transaction_tests::{message, open, part};
    use crate::services::agent_trace_db::{
        AgentTraceInsert, DiffTraceInsert, LOCAL_MESSAGE_ID_PREFIX, LOCAL_OBSERVATION_ID_PREFIX,
    };
    use crate::services::agent_trace_export::control_plane_contract::{
        check_message_row, check_observation_row, check_part_row, is_prefixed_session_id,
        take_proposed_part_metadata, Kind, ProposedPartMetadata, Violation, ViolationKind,
    };
    use crate::services::agent_trace_export::{
        AgentTraceExportReader, AGENT_TRACE_EXPORT_BATCH_SIZE,
    };
    use crate::services::agent_trace_sync::control_plane::{
        AuthenticatedControlPlaneClient, ControlPlaneError, CredentialStore,
    };
    use crate::services::auth::TokenResponse;
    use crate::services::hooks::{
        DIFF_TRACE_CODEX_SESSION_ID_PREFIX, DIFF_TRACE_OPENCODE_SESSION_ID_PREFIX,
        DIFF_TRACE_PI_SESSION_ID_PREFIX,
    };
    use crate::services::observability::traits::NoopLogger;
    use crate::services::sync::progress::NoopProgressReporter;
    use crate::services::token_storage::StoredTokens;

    struct FixedCredentialStore;

    impl CredentialStore for FixedCredentialStore {
        async fn load(&self) -> Result<Option<StoredTokens>, ControlPlaneError> {
            Ok(Some(StoredTokens {
                access_token: "access".to_string(),
                token_type: "Bearer".to_string(),
                expires_in: 3600,
                refresh_token: "refresh".to_string(),
                scope: None,
                stored_at_unix_seconds: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("clock after epoch")
                    .as_secs(),
            }))
        }

        async fn save(&self, _token: &TokenResponse) -> Result<StoredTokens, ControlPlaneError> {
            unreachable!("fixed credentials never refresh")
        }
    }

    type CapturedRequests = Arc<Mutex<Vec<(String, Value)>>>;

    #[derive(Clone, Copy, Default)]
    struct RemoteCursors {
        messages: i64,
        parts: i64,
        agent_traces: i64,
        agent_observations: i64,
    }

    fn start_control_plane() -> (String, CapturedRequests) {
        start_control_plane_with_cursors(RemoteCursors::default())
    }

    fn start_control_plane_with_cursors(cursors: RemoteCursors) -> (String, CapturedRequests) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind control plane");
        let base_url = format!("http://{}", listener.local_addr().expect("server addr"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let thread_requests = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    continue;
                };
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut request_line = String::new();
                let _ = reader.read_line(&mut request_line);
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let line = line.trim_end_matches(['\r', '\n']);
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut body);
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);

                let payload = if path.ends_with("/state") {
                    json!({"cursors": {
                        "messages": cursors.messages,
                        "parts": cursors.parts,
                        "diffTraces": 0,
                        "agentTraces": cursors.agent_traces,
                        "agentObservations": cursors.agent_observations,
                    }})
                } else {
                    let rows = body["rows"].as_array().cloned().unwrap_or_default();
                    let cursor = rows
                        .last()
                        .and_then(|row| row["sourceRowId"].as_i64())
                        .unwrap_or(0);
                    json!({"accepted": rows.len(), "cursor": cursor})
                };
                thread_requests
                    .lock()
                    .expect("requests lock")
                    .push((path, body));
                let payload = payload.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (base_url, requests)
    }

    async fn insert_observation(db: &RepositoryAgentTraceDb, id: i64) {
        db.execute(
            "INSERT INTO agent_observations
             (id, observation_id, session_id, agent_id, harness, observed_at_ms, payload)
             VALUES (?1, ?2, 'cc_session-a', NULL, 'claude', ?3, '{\"type\":\"claude_session_start\",\"source\":\"startup\"}')",
            (id, format!("obs-{id}"), 1_000 + id),
        )
        .await
        .expect("insert agent observation");
    }

    fn batch_streams(requests: &[(String, Value)]) -> Vec<&str> {
        let mut streams: Vec<&str> = requests
            .iter()
            .filter(|(path, _)| path.ends_with("/batch"))
            .map(|(_, body)| body["stream"].as_str().expect("stream field"))
            .collect();
        streams.sort_unstable();
        streams
    }

    fn test_client(base_url: String) -> AuthenticatedControlPlaneClient<FixedCredentialStore> {
        AuthenticatedControlPlaneClient::with_credential_store(
            reqwest::Client::builder()
                .tls_certs_only(Vec::new())
                .build()
                .expect("test http client"),
            base_url,
            "http://127.0.0.1:1",
            "client",
            FixedCredentialStore,
        )
    }

    #[tokio::test]
    async fn sync_uploads_four_streams_and_skips_local_diff_traces() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut db = open(&dir.path().join("agent-trace.db")).await;
        db.insert_conversation_event(message("m1"), part("m1"))
            .await
            .expect("insert message and part");
        db.insert_agent_trace(AgentTraceInsert {
            commit_id: "commit",
            commit_time_ms: 1,
            trace_json: "{}",
            agent_trace_id: "trace",
            url: "https://example.test/trace",
            remote_url: "https://example.test/repo.git",
            commit_patch_id: None,
        })
        .await
        .expect("insert agent trace");
        db.insert_diff_trace(DiffTraceInsert {
            time_ms: 1,
            session_id: "session",
            patch: "patch",
            model_id: None,
            tool_name: "tool",
            tool_version: None,
            payload_type: "patch",
        })
        .await
        .expect("insert diff trace");
        insert_observation(&db, 1).await;

        let (base_url, requests) = start_control_plane();
        let client = test_client(base_url);
        let reader = AgentTraceExportReader::new(&db, &NoopLogger);
        let mut reporter = NoopProgressReporter;

        let report = run_sync_async("repo", "source", &reader, &client, &mut reporter)
            .await
            .expect("sync converges");

        let requests = requests.lock().expect("requests lock").clone();
        assert_eq!(
            batch_streams(&requests),
            ["agent_observations", "agent_traces", "messages", "parts"]
        );

        assert_eq!(report.streams.messages.uploaded, 1);
        assert_eq!(report.streams.parts.uploaded, 1);
        assert_eq!(report.streams.agent_traces.uploaded, 1);
        assert_eq!(report.streams.agent_observations.uploaded, 1);
        assert_eq!(report.streams.agent_observations.final_cursor, 1);
    }

    #[tokio::test]
    async fn agent_observations_cursor_is_independent_of_other_stream_cursors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut db = open(&dir.path().join("agent-trace.db")).await;
        db.insert_conversation_event(message("m1"), part("m1"))
            .await
            .expect("insert message and part");
        for id in [2, 5, 9, 14] {
            insert_observation(&db, id).await;
        }

        let (base_url, requests) = start_control_plane_with_cursors(RemoteCursors {
            messages: 0,
            parts: 1,
            agent_traces: 3,
            agent_observations: 5,
        });
        let client = test_client(base_url);
        let reader = AgentTraceExportReader::new(&db, &NoopLogger);
        let mut reporter = NoopProgressReporter;

        let report = run_sync_async("repo", "source", &reader, &client, &mut reporter)
            .await
            .expect("sync converges");

        let requests = requests.lock().expect("requests lock").clone();
        assert_eq!(batch_streams(&requests), ["agent_observations", "messages"]);
        let observation_batches: Vec<&Value> = requests
            .iter()
            .filter(|(path, body)| {
                path.ends_with("/batch") && body["stream"] == "agent_observations"
            })
            .map(|(_, body)| body)
            .collect();
        assert_eq!(observation_batches.len(), 1);
        assert_eq!(observation_batches[0]["expectedCursor"], 5);
        let source_row_ids: Vec<i64> = observation_batches[0]["rows"]
            .as_array()
            .expect("rows array")
            .iter()
            .map(|row| row["sourceRowId"].as_i64().expect("sourceRowId"))
            .collect();
        assert_eq!(source_row_ids, [9, 14]);

        let streams = &report.streams;
        assert_eq!(
            [
                (
                    streams.messages.initial_cursor,
                    streams.messages.final_cursor
                ),
                (streams.parts.initial_cursor, streams.parts.final_cursor),
                (
                    streams.agent_traces.initial_cursor,
                    streams.agent_traces.final_cursor
                ),
                (
                    streams.agent_observations.initial_cursor,
                    streams.agent_observations.final_cursor
                ),
            ],
            [(0, 1), (1, 1), (3, 3), (5, 14)]
        );
        assert_eq!(streams.agent_observations.uploaded, 2);
    }

    #[tokio::test]
    async fn sync_sends_commit_patch_id_on_agent_traces_batch_without_replaying_acknowledged_rows()
    {
        const PATCH_ID: &str = "0123456789abcdef0123456789abcdef01234567";
        const RAW_TRACE_JSON: &str = "{\"b\": 1,\n  \"a\":2 }";

        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(&dir.path().join("agent-trace.db")).await;
        for (commit_id, commit_patch_id) in [
            ("acknowledged", Some(PATCH_ID)),
            ("with", Some(PATCH_ID)),
            ("without", None),
        ] {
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

        let (base_url, requests) = start_control_plane_with_cursors(RemoteCursors {
            agent_traces: 1,
            ..RemoteCursors::default()
        });
        let client = test_client(base_url);
        let reader = AgentTraceExportReader::new(&db, &NoopLogger);
        let mut reporter = NoopProgressReporter;

        let report = run_sync_async("repo", "source", &reader, &client, &mut reporter)
            .await
            .expect("sync converges");

        let requests = requests.lock().expect("requests lock").clone();
        assert_eq!(batch_streams(&requests), ["agent_traces"]);

        let rows: Vec<Value> = requests
            .iter()
            .filter(|(path, body)| path.ends_with("/batch") && body["stream"] == "agent_traces")
            .flat_map(|(_, body)| body["rows"].as_array().cloned().unwrap_or_default())
            .collect();
        let source_row_ids: Vec<i64> = rows
            .iter()
            .map(|row| row["sourceRowId"].as_i64().expect("sourceRowId"))
            .collect();
        assert_eq!(source_row_ids, [2, 3]);
        assert_eq!(rows[0]["commitPatchId"], PATCH_ID);
        assert!(rows[1]
            .as_object()
            .expect("row object")
            .get("commitPatchId")
            .is_some_and(Value::is_null));
        assert!(rows
            .iter()
            .all(|row| row["traceJson"] == RAW_TRACE_JSON && row["commitId"].is_string()));

        assert_eq!(report.streams.agent_traces.initial_cursor, 1);
        assert_eq!(report.streams.agent_traces.final_cursor, 3);
        assert_eq!(report.streams.agent_traces.uploaded, 2);
    }

    #[tokio::test]
    async fn local_only_export_uploads_only_exportable_rows_and_ends_cursors_on_them() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut db = open(&dir.path().join("agent-trace.db")).await;
        for id in ["cc:local:a", "m1", "cc:local:b", "m2", "cc:local:c"] {
            db.insert_conversation_event(message(id), part(id))
                .await
                .expect("insert event");
        }
        for id in (3..=120).chain([200, 250]) {
            insert_observation(&db, id).await;
        }
        db.execute(
            "UPDATE agent_observations SET payload = 'secret' WHERE id BETWEEN 4 AND 120",
            (),
        )
        .await
        .expect("make unprojectable");
        db.execute(
            "UPDATE agent_observations SET observation_id = 'local-250' WHERE id = 250",
            (),
        )
        .await
        .expect("mark local-only");

        let (base_url, requests) = start_control_plane();
        let client = test_client(base_url);
        let reader = AgentTraceExportReader::new(&db, &NoopLogger);
        let mut reporter = NoopProgressReporter;

        let report = run_sync_async("repo", "source", &reader, &client, &mut reporter)
            .await
            .expect("sync converges");

        let requests = requests.lock().expect("requests lock").clone();
        let uploaded = |stream: &str| -> Vec<i64> {
            requests
                .iter()
                .filter(|(path, body)| path.ends_with("/batch") && body["stream"] == stream)
                .flat_map(|(_, body)| body["rows"].as_array().cloned().unwrap_or_default())
                .map(|row| row["sourceRowId"].as_i64().expect("sourceRowId"))
                .collect()
        };
        assert_eq!(uploaded("messages"), [2, 4]);
        assert_eq!(uploaded("parts"), [2, 4]);
        assert_eq!(uploaded("agent_observations"), [3, 200]);
        assert_eq!(report.streams.messages.final_cursor, 4);
        assert_eq!(report.streams.parts.final_cursor, 4);
        assert_eq!(report.streams.agent_observations.final_cursor, 200);
        assert!(requests.iter().all(|(_, body)| {
            let body = body.to_string();
            !body.contains("cc:local:") && !body.contains("local-250") && !body.contains("secret")
        }));
    }

    struct Outbound {
        messages: Vec<Value>,
        parts: Vec<Value>,
        part_metadata: Vec<(String, ProposedPartMetadata)>,
        observations: Vec<Value>,
        batches: Vec<Value>,
        unpaired_messages: Vec<String>,
        violations: Vec<String>,
    }

    const STREAMS: [&str; 4] = ["messages", "parts", "agent_traces", "agent_observations"];

    fn inspect_outbound(requests: &[(String, Value)]) -> Outbound {
        let mut outbound = Outbound {
            messages: Vec::new(),
            parts: Vec::new(),
            part_metadata: Vec::new(),
            observations: Vec::new(),
            batches: Vec::new(),
            unpaired_messages: Vec::new(),
            violations: Vec::new(),
        };
        collect_batches(&mut outbound, requests);
        check_rows(&mut outbound);
        check_no_local_only_rows(&mut outbound);
        outbound
    }

    fn collect_batches(outbound: &mut Outbound, requests: &[(String, Value)]) {
        let mut cursors: std::collections::BTreeMap<String, i64> = STREAMS
            .iter()
            .map(|stream| ((*stream).to_owned(), 0))
            .collect();
        for (path, body) in requests {
            if !path.ends_with("/agent-trace/ingestion/batch") {
                if !path.ends_with("/agent-trace/ingestion/state") {
                    outbound.violations.push(format!("unexpected path {path}"));
                }
                continue;
            }
            let keys: Vec<&str> = body
                .as_object()
                .map(|object| object.keys().map(String::as_str).collect())
                .unwrap_or_default();
            if keys
                != [
                    "expectedCursor",
                    "repositoryId",
                    "rows",
                    "sourceInstanceId",
                    "stream",
                ]
            {
                outbound.violations.push(format!("batch keys {keys:?}"));
            }
            let stream = body["stream"].as_str().unwrap_or_default().to_owned();
            let Some(cursor) = cursors.get_mut(&stream) else {
                outbound
                    .violations
                    .push(format!("unknown stream {stream:?}"));
                continue;
            };
            let rows = body["rows"].as_array().cloned().unwrap_or_default();
            if body["expectedCursor"].as_i64() != Some(*cursor) {
                outbound.violations.push(format!(
                    "{stream} expectedCursor {} after cursor {cursor}",
                    body["expectedCursor"]
                ));
            }
            if rows.is_empty() || rows.len() > AGENT_TRACE_EXPORT_BATCH_SIZE {
                outbound
                    .violations
                    .push(format!("{stream} batch of {} rows", rows.len()));
            }
            for row in &rows {
                let source_row_id = row["sourceRowId"].as_i64().unwrap_or(-1);
                if source_row_id <= *cursor {
                    outbound.violations.push(format!(
                        "{stream} sourceRowId {source_row_id} after cursor {cursor}"
                    ));
                }
                *cursor = source_row_id;
            }
            outbound.batches.push(json!({
                "stream": stream,
                "expectedCursor": body["expectedCursor"],
                "rows": rows.len(),
            }));
            match stream.as_str() {
                "messages" => outbound.messages.extend(rows),
                "parts" => outbound.parts.extend(rows),
                "agent_observations" => outbound.observations.extend(rows),
                _ => {}
            }
        }
    }

    fn check_rows(outbound: &mut Outbound) {
        for part in &outbound.parts {
            let message_id = part["messageId"].as_str().unwrap_or_default();
            let mut part = part.clone();
            let metadata = take_proposed_part_metadata(&mut part);
            outbound
                .part_metadata
                .push((message_id.to_owned(), metadata));
            let part = &part;
            for violation in check_part_row(part) {
                outbound
                    .violations
                    .push(format!("part {message_id}: {violation:?}"));
            }
            let paired: Vec<&Value> = outbound
                .messages
                .iter()
                .filter(|message| {
                    message["sessionId"] == part["sessionId"]
                        && message["messageId"] == part["messageId"]
                })
                .collect();
            match paired.as_slice() {
                [message] => {
                    for violation in check_message_row(message, part) {
                        outbound
                            .violations
                            .push(format!("message {message_id}: {violation:?}"));
                    }
                }
                _ => outbound.violations.push(format!(
                    "part {message_id} pairs with {} messages",
                    paired.len()
                )),
            }
        }
        for message in &outbound.messages {
            let paired = outbound
                .parts
                .iter()
                .filter(|part| {
                    part["sessionId"] == message["sessionId"]
                        && part["messageId"] == message["messageId"]
                })
                .count();
            if paired == 0 {
                outbound
                    .unpaired_messages
                    .push(message["messageId"].as_str().unwrap_or_default().to_owned());
            }
        }
        for observation in &outbound.observations {
            for violation in observation_violations(observation) {
                outbound.violations.push(format!(
                    "observation {}: {violation:?}",
                    observation["observationId"]
                ));
            }
        }
    }

    const EXECUTION_OBSERVATION_TYPES: [&str; 8] = [
        "turn_started",
        "turn_ended",
        "request_started",
        "request_ended",
        "request_turn_linked",
        "input_observed",
        "session_consumption_observed",
        "session_usage_reported",
    ];

    fn observation_violations(observation: &Value) -> Vec<Violation> {
        let is_execution = observation["payload"]
            .as_str()
            .and_then(|payload| serde_json::from_str::<Value>(payload).ok())
            .is_some_and(|payload| {
                payload["type"]
                    .as_str()
                    .is_some_and(|kind| EXECUTION_OBSERVATION_TYPES.contains(&kind))
            });
        let unvendored_session_prefix = match observation["harness"].as_str() {
            Some("codex") if is_execution => Some(DIFF_TRACE_CODEX_SESSION_ID_PREFIX),
            Some("pi") if is_execution => Some(DIFF_TRACE_PI_SESSION_ID_PREFIX),
            Some("opencode") if is_execution => Some(DIFF_TRACE_OPENCODE_SESSION_ID_PREFIX),
            _ => None,
        };
        let has_unvendored_session_id = unvendored_session_prefix.is_some_and(|prefix| {
            observation["sessionId"]
                .as_str()
                .is_some_and(|id| is_prefixed_session_id(id, prefix))
        });
        check_observation_row(observation)
            .into_iter()
            .filter(|violation| {
                let expected_gap = match (violation.path.as_str(), &violation.kind) {
                    ("payload.type", ViolationKind::UnknownObservationType(kind)) => {
                        EXECUTION_OBSERVATION_TYPES.contains(&kind.as_str())
                    }
                    ("harness", ViolationKind::UnexpectedValue) => {
                        unvendored_session_prefix.is_some()
                    }
                    ("sessionId", ViolationKind::UnmatchedIdentity) => has_unvendored_session_id,
                    _ => false,
                };
                !expected_gap
            })
            .collect()
    }

    fn fixture_rows(fixture: &str) -> Vec<Value> {
        fixture
            .lines()
            .map(|line| serde_json::from_str(line).expect("fixture row"))
            .collect()
    }

    fn with(row: &Value, change: impl FnOnce(&mut Value)) -> Value {
        let mut row = row.clone();
        change(&mut row);
        row
    }

    fn violation(path: &str, kind: ViolationKind) -> Violation {
        Violation {
            path: path.to_owned(),
            kind,
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn execution_rows_conform_to_the_control_plane_contract_except_the_named_gaps() {
        let captured_claude_rows: Vec<Value> = fixture_rows(include_str!(
            "../agent_trace_export/fixtures/execution_observations/claude.jsonl"
        ))
        .iter()
        .map(|row| {
            with(row, |row| {
                row["sessionId"] = json!(format!("cc_{}", row["sessionId"].as_str().unwrap()));
            })
        })
        .collect();
        let codex_rows = fixture_rows(include_str!(
            "../agent_trace_export/fixtures/execution_observations/codex.jsonl"
        ));
        let pi_rows = fixture_rows(include_str!(
            "../agent_trace_export/fixtures/execution_observations/pi.jsonl"
        ));
        let opencode_rows = fixture_rows(include_str!(
            "../agent_trace_export/fixtures/execution_observations/opencode.jsonl"
        ));
        assert!(!captured_claude_rows.is_empty() && !codex_rows.is_empty() && !pi_rows.is_empty());
        assert!(!opencode_rows.is_empty());
        for row in captured_claude_rows
            .iter()
            .chain(&codex_rows)
            .chain(&pi_rows)
            .chain(&opencode_rows)
        {
            assert_eq!(observation_violations(row), [], "{row}");
        }

        let claude_row = &captured_claude_rows[0];
        let codex_row = &codex_rows[0];
        let pi_row = &pi_rows[0];
        let missing_session_id = || {
            vec![violation(
                "row",
                ViolationKind::RowKeys {
                    missing: vec!["sessionId".to_owned()],
                    unlisted: Vec::new(),
                },
            )]
        };
        let unknown_type = || {
            violation(
                "payload.type",
                ViolationKind::UnknownObservationType("turn_paused".to_owned()),
            )
        };
        let cases: [(&str, Value, Vec<Violation>); 9] = [
            (
                "claude row without sessionId",
                with(claude_row, |row| {
                    row.as_object_mut().expect("row").remove("sessionId");
                }),
                missing_session_id(),
            ),
            (
                "codex row without sessionId",
                with(codex_row, |row| {
                    row.as_object_mut().expect("row").remove("sessionId");
                }),
                missing_session_id(),
            ),
            (
                "claude row with an unprefixed sessionId",
                with(claude_row, |row| row["sessionId"] = json!("bf9cb259")),
                vec![violation("sessionId", ViolationKind::UnmatchedIdentity)],
            ),
            (
                "string observedAtMs",
                with(claude_row, |row| row["observedAtMs"] = json!("1")),
                vec![violation(
                    "observedAtMs",
                    ViolationKind::WrongKind(Kind::Integer),
                )],
            ),
            (
                "non-object payload",
                with(claude_row, |row| row["payload"] = json!("[]")),
                vec![violation("payload", ViolationKind::NotJsonObject)],
            ),
            (
                "unknown non-execution type",
                with(claude_row, |row| {
                    row["payload"] = json!(r#"{"type":"turn_paused"}"#);
                }),
                vec![unknown_type()],
            ),
            (
                "codex row with a non-execution type",
                with(codex_row, |row| {
                    row["payload"] = json!(r#"{"type":"turn_paused"}"#);
                }),
                vec![
                    violation("sessionId", ViolationKind::UnmatchedIdentity),
                    violation("harness", ViolationKind::UnexpectedValue),
                    unknown_type(),
                ],
            ),
            (
                "pi row with a non-execution type",
                with(pi_row, |row| {
                    row["payload"] = json!(r#"{"type":"turn_paused"}"#);
                }),
                vec![
                    violation("sessionId", ViolationKind::UnmatchedIdentity),
                    violation("harness", ViolationKind::UnexpectedValue),
                    unknown_type(),
                ],
            ),
            (
                "pi execution row under the codex session prefix",
                with(pi_row, |row| {
                    row["sessionId"] = json!("cx_01a27a07-a668-74c2-8b1c-75757ab62ccd");
                }),
                vec![violation("sessionId", ViolationKind::UnmatchedIdentity)],
            ),
        ];
        for (name, row, expected) in cases {
            assert_eq!(observation_violations(&row), expected, "{name}");
        }
    }

    #[test]
    fn execution_session_id_gaps_admit_only_valid_cx_pi_and_oc_identities() {
        let codex_row = &fixture_rows(include_str!(
            "../agent_trace_export/fixtures/execution_observations/codex.jsonl"
        ))[0];
        let pi_row = &fixture_rows(include_str!(
            "../agent_trace_export/fixtures/execution_observations/pi.jsonl"
        ))[0];
        let opencode_row = &fixture_rows(include_str!(
            "../agent_trace_export/fixtures/execution_observations/opencode.jsonl"
        ))[0];
        for (row, malformed_ids) in [
            (
                codex_row,
                [
                    "01a27a12-49b7-7b02-907f-5969e746c4df",
                    "cx_",
                    "",
                    "xcx_01a27a12",
                ],
            ),
            (
                pi_row,
                [
                    "01a27a07-a668-74c2-8b1c-75757ab62ccd",
                    "pi_",
                    "",
                    "xpi_01a27a07",
                ],
            ),
            (
                opencode_row,
                [
                    "ses_d8ef80bd6ffeQM1E4MBv7Fe7bZ",
                    "oc_",
                    "",
                    "pi_ses_d8ef80bd6ffeQM1E4MBv7Fe7bZ",
                ],
            ),
        ] {
            assert_eq!(observation_violations(row), []);
            for malformed in malformed_ids {
                let row = with(row, |row| row["sessionId"] = json!(malformed));
                assert_eq!(
                    observation_violations(&row),
                    [violation("sessionId", ViolationKind::UnmatchedIdentity)],
                    "sessionId {malformed:?}"
                );
            }
        }
    }

    fn check_no_local_only_rows(outbound: &mut Outbound) {
        let local_message = outbound
            .messages
            .iter()
            .chain(&outbound.parts)
            .filter(|row| {
                row["messageId"]
                    .as_str()
                    .is_some_and(|id| id.starts_with(LOCAL_MESSAGE_ID_PREFIX))
            })
            .count();
        let local_observation = outbound
            .observations
            .iter()
            .filter(|row| {
                row["observationId"]
                    .as_str()
                    .is_some_and(|id| id.starts_with(LOCAL_OBSERVATION_ID_PREFIX))
            })
            .count();
        if local_message + local_observation > 0 {
            outbound.violations.push(format!(
                "{local_message} local-only message rows and {local_observation} local-only observation rows"
            ));
        }
    }

    async fn stored_rows(db: &RepositoryAgentTraceDb) -> (Vec<Value>, Vec<Value>) {
        let parts = db
            .query_map(
                "SELECT id, message_id, type, text FROM parts ORDER BY id",
                (),
                |row| {
                    Ok(json!({
                        "id": row.get::<i64>(0)?,
                        "message_id": row.get::<String>(1)?,
                        "type": row.get::<String>(2)?,
                        "text": row.get::<String>(3)?,
                    }))
                },
            )
            .await
            .expect("stored parts");
        let observations = db
            .query_map(
                "SELECT id, observation_id, agent_id, payload FROM agent_observations ORDER BY id",
                (),
                |row| {
                    Ok(json!({
                        "id": row.get::<i64>(0)?,
                        "observation_id": row.get::<String>(1)?,
                        "agent_id": row.get::<Option<String>>(2)?,
                        "payload": row.get::<String>(3)?,
                    }))
                },
            )
            .await
            .expect("stored observations");
        (parts, observations)
    }

    #[tokio::test]
    #[ignore = "requires SCE_SMOKE_AGENT_TRACE_DB and SCE_SMOKE_DUMP"]
    async fn claude_smoke_database_outbound_bodies_conform_to_the_contract() {
        let var = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set"));
        let db =
            RepositoryAgentTraceDb::open_without_migrations_at(var("SCE_SMOKE_AGENT_TRACE_DB"))
                .await
                .expect("open smoke database");
        let (base_url, requests) = start_control_plane();
        let client = test_client(base_url);
        let reader = AgentTraceExportReader::new(&db, &NoopLogger);
        let mut reporter = NoopProgressReporter;
        run_sync_async("repo", "source", &reader, &client, &mut reporter)
            .await
            .expect("sync converges");

        let requests = requests.lock().expect("requests lock").clone();
        let outbound = inspect_outbound(&requests);
        let (stored_parts, stored_observations) = stored_rows(&db).await;
        let dump = json!({
            "parts": stored_parts,
            "observations": stored_observations,
            "exported": {
                "messages": outbound.messages,
                "parts": outbound.parts,
                "observations": outbound.observations,
            },
            "batches": outbound.batches,
            "unpaired_messages": outbound.unpaired_messages,
            "violations": outbound.violations,
        });
        std::fs::write(var("SCE_SMOKE_DUMP"), dump.to_string()).expect("write dump");

        assert_eq!(outbound.violations, Vec::<String>::new());
    }

    mod outbound_contract {
        use std::collections::BTreeSet;
        use std::path::PathBuf;

        use serde_json::{json, Value};

        use super::{
            inspect_outbound, open, run_sync_async, start_control_plane,
            start_control_plane_with_cursors, stored_rows, test_client, RemoteCursors,
        };
        use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
        use crate::services::agent_trace_export::{
            AgentTraceExportReader, AGENT_TRACE_EXPORT_BATCH_SIZE,
        };
        use crate::services::hooks::claude_fixture::claude_fixture;
        use crate::services::hooks::claude_observation::capture_claude_observation_at;
        use crate::services::hooks::{
            parse_conversation_trace_request, persist_conversation_trace_request,
        };
        use crate::services::observability::traits::NoopLogger;
        use crate::services::sync::progress::NoopProgressReporter;

        const PAGED_RESULTS: usize = 110;
        const HISTORICAL_TEXT: &str = "historical-local-only-secret";
        const OVERSIZED_TOOL_USE_ID_BYTES: usize = 3_100;
        const OVERSIZED_TASK_ID_BYTES: usize = 4_000;
        const LARGE_RESPONSE_BYTES: usize = 20_000;
        const PART_TEXT_MAX_BYTES: usize = 40_960;

        const NEW_OBSERVATION_TYPES: [&str; 9] = [
            "claude_stop",
            "claude_user_prompt_submit",
            "claude_config_change",
            "claude_cwd_changed",
            "claude_pre_skill_shell_command",
            "claude_task_created",
            "claude_task_completed",
            "claude_notification",
            "claude_setup",
        ];

        struct Capture {
            dir: tempfile::TempDir,
            db: RepositoryAgentTraceDb,
            next_observed_at_ms: i64,
        }

        impl Capture {
            async fn new() -> Self {
                let dir = tempfile::tempdir().expect("tempdir");
                let db = open(&dir.path().join("agent-trace.db")).await;
                Self {
                    dir,
                    db,
                    next_observed_at_ms: 1_000,
                }
            }

            fn db_path(&self) -> PathBuf {
                self.dir.path().join("agent-trace.db")
            }

            fn empty_transcript(&self, name: &str) -> String {
                let path = self.dir.path().join(format!("{name}.jsonl"));
                std::fs::write(&path, "").expect("transcript");
                path.to_string_lossy().into_owned()
            }

            async fn conversation_trace(&mut self, event: &Value) {
                let request = parse_conversation_trace_request(&event.to_string())
                    .expect("conversation-trace request");
                let stdout =
                    persist_conversation_trace_request(&mut self.db, &request, Some(&NoopLogger))
                        .await
                        .expect("conversation-trace capture");
                assert_eq!(stdout, "", "{}", event["hook_event_name"]);
            }

            async fn claude_observation(&mut self, mut event: Value) {
                event["transcript_path"] = json!(self.empty_transcript("main"));
                if event.get("agent_transcript_path").is_some() {
                    let agent_id = event["agent_id"].as_str().expect("agent_id").to_owned();
                    event["agent_transcript_path"] =
                        json!(self.empty_transcript(&format!("agent-{agent_id}")));
                }
                self.next_observed_at_ms += 1;
                let stdout = capture_claude_observation_at(
                    &self.db_path(),
                    &event,
                    self.next_observed_at_ms,
                )
                .await;
                assert_eq!(stdout, "", "{}", event["hook_event_name"]);
            }

            async fn historical(&self, label: &str) {
                let message_id = format!("cc:local:result:toolu_historical_{label}");
                self.db
                    .execute(
                        "INSERT INTO messages (session_id, message_id, role, generated_at_unix_ms)
                         VALUES ('cc_historical', ?1, 'assistant', 1)",
                        [message_id.as_str()],
                    )
                    .await
                    .expect("historical message");
                self.db
                    .execute(
                        "INSERT INTO parts (type, text, message_id, session_id, generated_at_unix_ms)
                         VALUES ('tool_result', ?1, ?2, 'cc_historical', 1)",
                        [HISTORICAL_TEXT, message_id.as_str()],
                    )
                    .await
                    .expect("historical part");
                self.db
                    .execute(
                        "INSERT INTO agent_observations
                         (observation_id, session_id, agent_id, harness, observed_at_ms, payload)
                         VALUES (?1, 'cc_historical', NULL, 'claude', 1, ?2)",
                        [
                            format!("local-historical-{label}"),
                            format!(r#"{{"type":"claude_stop","secret":"{HISTORICAL_TEXT}"}}"#),
                        ],
                    )
                    .await
                    .expect("historical observation");
            }
        }

        fn tool_result(tool_use_id: &str) -> Value {
            let mut event = claude_fixture("PostToolUse-Read");
            event["tool_use_id"] = json!(tool_use_id);
            event
        }

        fn oversized_tool_use_id() -> String {
            format!("toolu_{}", "x".repeat(OVERSIZED_TOOL_USE_ID_BYTES))
        }

        fn oversized_task_id() -> String {
            "9".repeat(OVERSIZED_TASK_ID_BYTES)
        }

        async fn seed() -> Capture {
            let mut capture = Capture::new().await;
            capture.historical("first").await;

            for name in [
                "UserPromptSubmit",
                "UserPromptExpansion-slash_command",
                "PreToolUse-Read",
                "PostToolUse-Read",
                "PreToolUse-Write",
                "PostToolUse-Write",
                "PostToolUseFailure-Bash",
                "PostToolBatch-parallel",
            ] {
                capture.conversation_trace(&claude_fixture(name)).await;
            }
            let mut mcp = tool_result("toolu_contract_mcp");
            mcp["tool_name"] = json!("mcp__docs__search");
            capture.conversation_trace(&mcp).await;
            let mut large = tool_result("toolu_contract_large_response");
            large["tool_response"] = json!("r".repeat(LARGE_RESPONSE_BYTES));
            capture.conversation_trace(&large).await;
            capture
                .conversation_trace(&tool_result(&oversized_tool_use_id()))
                .await;

            capture.historical("middle").await;

            for name in [
                "SessionStart-startup",
                "Stop",
                "UserPromptSubmit",
                "ConfigChange-local_settings",
                "CwdChanged",
                "PreSkillShellCommand-claude",
                "TaskCreated",
                "TaskCompleted",
                "Notification-idle_prompt",
                "Setup-init",
                "SubagentStart",
                "SubagentStop-resumed-1",
                "SubagentStop-resumed-2",
            ] {
                capture.claude_observation(claude_fixture(name)).await;
            }
            let mut oversized_task = claude_fixture("TaskCreated");
            oversized_task["task_id"] = json!(oversized_task_id());
            capture.claude_observation(oversized_task).await;

            for index in 0..PAGED_RESULTS {
                capture
                    .conversation_trace(&tool_result(&format!("toolu_contract_page_{index:03}")))
                    .await;
            }
            capture.historical("last").await;
            capture
        }

        fn is_withheld_part(part: &Value) -> bool {
            part["message_id"]
                .as_str()
                .is_some_and(|id| id.contains(&oversized_tool_use_id()))
        }

        fn is_withheld_observation(observation: &Value) -> bool {
            observation["payload"]
                .as_str()
                .is_some_and(|payload| payload.contains(&oversized_task_id()))
        }

        fn expected_ids(
            rows: &[Value],
            id_key: &str,
            local_prefix: &str,
            withheld: fn(&Value) -> bool,
        ) -> Vec<i64> {
            rows.iter()
                .filter(|row| {
                    !row[id_key]
                        .as_str()
                        .unwrap_or_default()
                        .starts_with(local_prefix)
                })
                .filter(|row| !withheld(row))
                .map(|row| row["id"].as_i64().expect("id"))
                .collect()
        }

        fn source_row_ids(rows: &[Value]) -> Vec<i64> {
            rows.iter()
                .map(|row| row["sourceRowId"].as_i64().expect("sourceRowId"))
                .collect()
        }

        fn message_kind(message_id: &str) -> &str {
            match message_id.match_indices(':').nth(1) {
                Some((index, _)) if message_id.starts_with("cc:") => &message_id[..=index],
                _ if uuid::Uuid::parse_str(message_id)
                    .is_ok_and(|uuid| uuid.get_version_num() == 7) =>
                {
                    "<uuidv7>"
                }
                _ => message_id,
            }
        }

        async fn sync(
            capture: &Capture,
        ) -> (Vec<(String, Value)>, super::super::AgentTraceSyncReport) {
            let (base_url, requests) = start_control_plane();
            let client = test_client(base_url);
            let reader = AgentTraceExportReader::new(&capture.db, &NoopLogger);
            let mut reporter = NoopProgressReporter;
            let report = run_sync_async("repo", "source", &reader, &client, &mut reporter)
                .await
                .expect("sync converges");
            let requests = requests.lock().expect("requests lock").clone();
            (requests, report)
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn captured_batch_bodies_conform_and_carry_every_new_capture_kind() {
            let capture = seed().await;
            let (requests, _) = sync(&capture).await;
            let outbound = inspect_outbound(&requests);

            assert_eq!(outbound.violations, Vec::<String>::new());

            let kinds: BTreeSet<&str> = outbound
                .parts
                .iter()
                .map(|part| message_kind(part["messageId"].as_str().expect("messageId")))
                .collect();
            assert_eq!(
                kinds,
                BTreeSet::from([
                    "<uuidv7>",
                    "cc:attempt:",
                    "cc:batch:",
                    "cc:expansion:",
                    "cc:mcp:",
                    "cc:patch:",
                    "cc:result:",
                    "cc:subagent:",
                    "cc:tool:",
                ])
            );
            let subagent_responses = outbound
                .parts
                .iter()
                .filter(|part| {
                    part["messageId"]
                        .as_str()
                        .is_some_and(|id| id.starts_with("cc:subagent:"))
                })
                .count();
            assert_eq!(subagent_responses, 2);

            assert_eq!(outbound.part_metadata.len(), outbound.parts.len());
            for (message_id, metadata) in &outbound.part_metadata {
                let kind = message_kind(message_id);
                let expected = match kind {
                    "cc:attempt:" | "cc:batch:" | "cc:mcp:" | "cc:patch:" | "cc:result:"
                    | "cc:tool:" => [Some(message_id[kind.len()..].to_owned()), None, None],
                    "cc:subagent:" => [
                        None,
                        Some("afcffb688b1e171ac".to_owned()),
                        Some("general-purpose".to_owned()),
                    ],
                    _ => [None, None, None],
                };
                assert_eq!(metadata, &expected, "{message_id}");
            }

            let observation_types: BTreeSet<String> = outbound
                .observations
                .iter()
                .map(|row| {
                    let payload: Value =
                        serde_json::from_str(row["payload"].as_str().expect("payload"))
                            .expect("payload JSON");
                    payload["type"].as_str().expect("type").to_owned()
                })
                .collect();
            for observation_type in NEW_OBSERVATION_TYPES.into_iter().chain([
                "claude_session_start",
                "claude_subagent_start",
                "claude_subagent_stop",
                "turn_started",
                "turn_ended",
            ]) {
                assert!(
                    observation_types.contains(observation_type),
                    "{observation_type}: {observation_types:?}"
                );
            }

            let large = outbound
                .parts
                .iter()
                .find(|part| part["messageId"] == "cc:result:toolu_contract_large_response")
                .expect("large response part");
            let large_text = large["text"].as_str().expect("text");
            let large_part: Value = serde_json::from_str(large_text).expect("part JSON");
            assert_eq!(large_part["truncated"], true);
            assert!(
                large_text.len() <= PART_TEXT_MAX_BYTES,
                "{}",
                large_text.len()
            );

            for (_, body) in &requests {
                let text = body.to_string();
                assert!(!text.contains("cc:local:"));
                assert!(!text.contains(HISTORICAL_TEXT));
                assert!(!text.contains(&oversized_task_id()));
                if body["stream"] != "messages" {
                    assert!(!text.contains(&oversized_tool_use_id()));
                }
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn batches_page_past_withheld_and_historical_rows_and_cursors_end_on_the_last_upload()
        {
            let capture = seed().await;
            let (requests, report) = sync(&capture).await;
            let outbound = inspect_outbound(&requests);
            assert_eq!(outbound.violations, Vec::<String>::new());

            let (stored_parts, stored_observations) = stored_rows(&capture.db).await;
            assert_eq!(
                stored_parts
                    .iter()
                    .filter(|part| is_withheld_part(part))
                    .count(),
                1
            );
            assert_eq!(
                stored_observations
                    .iter()
                    .filter(|observation| is_withheld_observation(observation))
                    .count(),
                1
            );
            let expected_parts =
                expected_ids(&stored_parts, "message_id", "cc:local:", is_withheld_part);
            let expected_observations = expected_ids(
                &stored_observations,
                "observation_id",
                "local-",
                is_withheld_observation,
            );
            assert!(expected_parts.len() > AGENT_TRACE_EXPORT_BATCH_SIZE);
            assert_eq!(source_row_ids(&outbound.parts), expected_parts);
            assert_eq!(
                source_row_ids(&outbound.observations),
                expected_observations
            );
            assert_eq!(
                outbound.unpaired_messages,
                [format!("cc:result:{}", oversized_tool_use_id())]
            );
            assert_eq!(outbound.messages.len(), outbound.parts.len() + 1);

            let part_batches: Vec<u64> = outbound
                .batches
                .iter()
                .filter(|batch| batch["stream"] == "parts")
                .map(|batch| batch["rows"].as_u64().expect("rows"))
                .collect();
            assert_eq!(part_batches[0], AGENT_TRACE_EXPORT_BATCH_SIZE as u64);
            assert_eq!(
                part_batches.iter().sum::<u64>(),
                expected_parts.len() as u64
            );
            let streams: BTreeSet<&str> = outbound
                .batches
                .iter()
                .map(|batch| batch["stream"].as_str().expect("stream"))
                .collect();
            assert_eq!(
                streams,
                BTreeSet::from(["agent_observations", "messages", "parts"])
            );

            let streams = &report.streams;
            assert_eq!(
                streams.parts.final_cursor,
                *expected_parts.last().expect("parts")
            );
            assert_eq!(
                streams.agent_observations.final_cursor,
                *expected_observations.last().expect("observations")
            );
            assert_eq!(
                streams.messages.final_cursor,
                *source_row_ids(&outbound.messages).last().expect("messages")
            );
            assert_eq!(streams.parts.uploaded, expected_parts.len());
            assert_eq!(
                streams.agent_observations.uploaded,
                expected_observations.len()
            );

            let (base_url, repeat) = start_control_plane_with_cursors(RemoteCursors {
                messages: streams.messages.final_cursor,
                parts: streams.parts.final_cursor,
                agent_traces: 0,
                agent_observations: streams.agent_observations.final_cursor,
            });
            let client = test_client(base_url);
            let reader = AgentTraceExportReader::new(&capture.db, &NoopLogger);
            let mut reporter = NoopProgressReporter;
            run_sync_async("repo", "source", &reader, &client, &mut reporter)
                .await
                .expect("repeat sync converges");
            let repeat = repeat.lock().expect("requests lock").clone();
            assert!(
                repeat.iter().all(|(path, _)| path.ends_with("/state")),
                "{repeat:?}"
            );
        }
    }
}
