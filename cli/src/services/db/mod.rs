use std::{
    fs,
    marker::PhantomData,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result};
use rand::SeedableRng;

use crate::services::config::{AgentTraceDbRetryConfig, DatabaseRetryConfig};
use crate::services::lifecycle::{
    HealthCategory, HealthFixability, HealthProblem, HealthProblemKind, HealthSeverity,
};
use crate::services::resilience::{run_with_retry_elapsed, RetryOperation, RetryPolicy};

const MIGRATIONS_TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS __sce_migrations (
    id TEXT PRIMARY KEY,
    applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
)";
const SELECT_MIGRATION_SQL: &str = "SELECT id FROM __sce_migrations WHERE id = ?1 LIMIT 1";
const INSERT_MIGRATION_SQL: &str = "INSERT INTO __sce_migrations (id) VALUES (?1)";
const ENCRYPTION_CIPHER_AEGIS256: &str = "aegis256";
const CONNECTION_OPEN_RETRY_POLICY: RetryPolicy = RetryPolicy::builtin(3, 1_000, 25, 200);
const CONNECTION_OPEN_RETRY_HINT: &str = "retry after the database lock clears; if the issue persists, stop other SCE processes using this database and rerun the command";
const QUERY_RETRY_POLICY: RetryPolicy = RetryPolicy::builtin(5, 200, 25, 100);
const MIGRATION_RETRY_POLICY: RetryPolicy = RetryPolicy::builtin(10, 1_000, 25, 200);
const QUERY_RETRY_HINT: &str = "retry after the database lock clears; if the issue persists, stop other SCE processes using this database and rerun the command";
const AGENT_TRACE_DB_BUSY_TIMEOUT_MS: u64 = 1_000;
const AUTH_DB_BUSY_TIMEOUT_MS: u64 = 1_000;
const MIGRATIONS_TABLE_EXISTS_SQL: &str =
    "SELECT name FROM sqlite_master WHERE type = 'table' AND name = '__sce_migrations' LIMIT 1";
const SELECT_APPLIED_MIGRATIONS_SQL: &str = "SELECT id FROM __sce_migrations";
const AGENT_TRACE_DB_CONTENTION_DEADLINE_MS: u64 = 2_250;
const AGENT_TRACE_DB_WRITE_CONTENTION_MAX_ATTEMPTS: u32 = 2;
const AGENT_TRACE_DB_WRITE_CONTENTION_BACKOFF_CAP_MS: u64 = 100;

pub mod encryption_key;
mod open_lock;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DatabaseKind {
    Local,
    AgentTrace,
    Auth,
}

pub trait DbSpec {
    fn db_name() -> &'static str;

    fn db_path() -> Result<PathBuf>;

    fn migrations() -> &'static [(&'static str, &'static str)];

    const KIND: DatabaseKind;
}

pub fn collect_db_path_health(db_name: &str, db_path: &Path, problems: &mut Vec<HealthProblem>) {
    let db_name_title = sentence_case(db_name);

    let Some(parent) = db_path.parent() else {
        problems.push(HealthProblem {
            kind: HealthProblemKind::UnableToResolveStateRoot,
            category: HealthCategory::GlobalState,
            severity: HealthSeverity::Error,
            fixability: HealthFixability::ManualOnly,
            summary: format!(
                "Unable to resolve parent directory for {db_name} path '{}'.",
                db_path.display()
            ),
            remediation: String::from("Verify that the current platform exposes a writable SCE state directory before rerunning 'sce doctor'."),
            next_action: "manual_steps",
        });
        return;
    };

    if !parent.exists() {
        problems.push(HealthProblem {
            kind: HealthProblemKind::UnableToResolveStateRoot,
            category: HealthCategory::GlobalState,
            severity: HealthSeverity::Error,
            fixability: HealthFixability::AutoFixable,
            summary: format!(
                "{db_name_title} parent directory '{}' does not exist.",
                parent.display()
            ),
            remediation: format!(
                "Run 'sce doctor --fix' to create the canonical {db_name} parent directory at '{}'.",
                parent.display()
            ),
            next_action: "doctor_fix",
        });
    } else if !parent.is_dir() {
        problems.push(HealthProblem {
            kind: HealthProblemKind::UnableToResolveStateRoot,
            category: HealthCategory::GlobalState,
            severity: HealthSeverity::Error,
            fixability: HealthFixability::ManualOnly,
            summary: format!(
                "{db_name_title} parent path '{}' is not a directory.",
                parent.display()
            ),
            remediation: format!(
                "Replace '{}' with a writable directory before rerunning 'sce doctor'.",
                parent.display()
            ),
            next_action: "manual_steps",
        });
    }

    if db_path.exists() && !db_path.is_file() {
        problems.push(HealthProblem {
            kind: HealthProblemKind::UnableToResolveStateRoot,
            category: HealthCategory::GlobalState,
            severity: HealthSeverity::Error,
            fixability: HealthFixability::ManualOnly,
            summary: format!(
                "{db_name_title} path '{}' is not a file.",
                db_path.display()
            ),
            remediation: format!(
                "Replace '{}' with a writable {db_name} file path before rerunning 'sce doctor'.",
                db_path.display()
            ),
            next_action: "manual_steps",
        });
    }
}

pub fn bootstrap_db_parent(db_name: &str, db_path: &Path) -> Result<PathBuf> {
    let parent = db_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{db_name} path has no parent: {}", db_path.display()))?;

    fs::create_dir_all(parent).with_context(|| {
        format!(
            "failed to create {db_name} parent directory: {}",
            parent.display()
        )
    })?;

    Ok(parent.to_path_buf())
}

fn sentence_case(value: &str) -> String {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };

    first.to_uppercase().collect::<String>() + chars.as_str()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OpenMode {
    CreateIfMissing,
    ExistingReadOnly,
}

fn ensure_db_parent_dir(db_name: &str, db_path: &Path) -> Result<()> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create {db_name} parent directory: {}",
                parent.display()
            )
        })?;
    }

    Ok(())
}

async fn run_embedded_migrations(
    conn: &turso::Connection,
    db_name: &str,
    migrations: &[(&str, &str)],
) -> Result<()> {
    ensure_migrations_table(conn, db_name).await?;

    for (id, sql) in migrations {
        if is_migration_applied(conn, db_name, id).await? {
            continue;
        }

        apply_migration(conn, db_name, id, sql).await?;
    }

    Ok(())
}
async fn ensure_migrations_table(conn: &turso::Connection, db_name: &str) -> Result<()> {
    conn.execute(MIGRATIONS_TABLE_SQL, ())
        .await
        .map_err(|e| anyhow::anyhow!("{db_name} migration metadata setup failed: {e}"))?;

    Ok(())
}

async fn is_migration_applied(conn: &turso::Connection, db_name: &str, id: &str) -> Result<bool> {
    let mut rows = conn
        .query(SELECT_MIGRATION_SQL, (id,))
        .await
        .map_err(|e| anyhow::anyhow!("{db_name} migration metadata query failed for {id}: {e}"))?;

    rows.next()
        .await
        .map(|row| row.is_some())
        .map_err(|e| anyhow::anyhow!("{db_name} migration metadata row fetch failed for {id}: {e}"))
}

async fn apply_migration(
    conn: &turso::Connection,
    db_name: &str,
    id: &str,
    sql: &str,
) -> Result<()> {
    conn.execute_batch(sql)
        .await
        .map_err(|e| anyhow::anyhow!("{db_name} migration {id} failed: {e}"))?;
    conn.execute(INSERT_MIGRATION_SQL, (id,))
        .await
        .map_err(|e| anyhow::anyhow!("{db_name} migration metadata record failed for {id}: {e}"))?;

    Ok(())
}

async fn execute_insert_pair_if_absent_body(
    tx: &turso::transaction::Transaction<'_>,
    db_name: &str,
    pair: &InsertPairIfAbsent<'_>,
    fail_before_second: bool,
) -> std::result::Result<bool, WriteAttemptFailure> {
    let InsertPairIfAbsent {
        exists,
        first,
        second,
    } = pair;
    let mut rows = tx
        .query(exists.sql, exists.params.clone())
        .await
        .map_err(|e| {
            classify_turso_error(
                db_name,
                &format!("existence check failed: {}", exists.sql),
                &e,
            )
        })?;
    let already_exists = rows
        .next()
        .await
        .map_err(|e| {
            classify_turso_error(
                db_name,
                &format!("existence row fetch failed: {}", exists.sql),
                &e,
            )
        })?
        .is_some();

    if already_exists {
        return Ok(false);
    }

    tx.execute(first.sql, first.params.clone())
        .await
        .map_err(|e| {
            classify_turso_error(db_name, &format!("execute failed: {}", first.sql), &e)
        })?;

    if fail_before_second {
        return Err(WriteAttemptFailure::Deterministic(anyhow::anyhow!(
            "{db_name} injected failure before second statement (test-only)"
        )));
    }

    tx.execute(second.sql, second.params.clone())
        .await
        .map_err(|e| {
            classify_turso_error(db_name, &format!("execute failed: {}", second.sql), &e)
        })?;

    Ok(true)
}

pub struct InsertPairIfAbsent<'a> {
    pub exists: TransactionStatement<'a>,
    pub first: TransactionStatement<'a>,
    pub second: TransactionStatement<'a>,
}

pub struct TransactionStatement<'a> {
    sql: &'a str,
    params: turso::params::Params,
    expected_rows_affected: Option<u64>,
}

impl<'a> TransactionStatement<'a> {
    pub fn new(sql: &'a str, params: impl turso::params::IntoParams) -> Result<Self> {
        let params = turso::params::IntoParams::into_params(params)
            .map_err(|e| anyhow::anyhow!("parameter conversion failed: {sql}: {e}"))?;

        Ok(Self {
            sql,
            params,
            expected_rows_affected: None,
        })
    }

    pub fn expect_rows_affected(mut self, expected: u64) -> Self {
        self.expected_rows_affected = Some(expected);
        self
    }
}

fn is_retryable_turso_error(error: &turso::Error) -> bool {
    matches!(error, turso::Error::Busy(_) | turso::Error::BusySnapshot(_))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DatabaseLocked {
    db_name: &'static str,
}

impl std::fmt::Display for DatabaseLocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} database is locked by another process", self.db_name)
    }
}

impl std::error::Error for DatabaseLocked {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TursoBusy;

impl std::fmt::Display for TursoBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "database is busy")
    }
}

impl std::error::Error for TursoBusy {}

fn turso_open_error(error: &turso::Error, message: String) -> anyhow::Error {
    if is_retryable_turso_error(error) {
        anyhow::Error::new(TursoBusy).context(message)
    } else {
        anyhow::Error::msg(message)
    }
}

fn is_database_lock_conflict(error: &anyhow::Error) -> bool {
    error.is::<open_lock::SharedLockConflict>() || error.is::<TursoBusy>()
}

enum WriteAttemptFailure {
    Retryable(anyhow::Error),
    Deterministic(anyhow::Error),
}

trait WriteAttempt<T> {
    async fn run(&mut self, attempt: u32) -> std::result::Result<T, WriteAttemptFailure>;
}

impl<T, F, Fut> WriteAttempt<T> for F
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, WriteAttemptFailure>>,
{
    async fn run(&mut self, attempt: u32) -> std::result::Result<T, WriteAttemptFailure> {
        self(attempt).await
    }
}

struct PlainWriteAttempt<A>(A);

impl<T, A: WriteAttempt<T>> RetryOperation<T> for PlainWriteAttempt<A> {
    async fn run(&mut self, attempt: u32) -> Result<T> {
        self.0
            .run(attempt)
            .await
            .map_err(WriteAttemptFailure::into_error)
    }
}

struct CasPlainAttempt<A>(A);

impl<A: WriteAttempt<bool>> RetryOperation<CasBatchAttemptOutcome> for CasPlainAttempt<A> {
    async fn run(&mut self, attempt: u32) -> Result<CasBatchAttemptOutcome> {
        match self.0.run(attempt).await {
            Ok(applied) => Ok(CasBatchAttemptOutcome::Settled(applied)),
            Err(failure) => cas_batch_failure_into_attempt_result(failure),
        }
    }
}

struct InsertPairsAttempt<'a, 'b> {
    conn: &'a mut turso::Connection,
    db_name: &'a str,
    pairs: &'a [InsertPairIfAbsent<'b>],
    fail_before_second_at: Option<usize>,
}

impl WriteAttempt<Vec<bool>> for InsertPairsAttempt<'_, '_> {
    async fn run(&mut self, _attempt: u32) -> std::result::Result<Vec<bool>, WriteAttemptFailure> {
        let db_name = self.db_name;
        let tx = turso::transaction::Transaction::new(
            &mut *self.conn,
            turso::transaction::TransactionBehavior::Immediate,
        )
        .await
        .map_err(|e| classify_turso_error(db_name, "failed to begin transaction", &e))?;

        let mut inserted = Vec::with_capacity(self.pairs.len());
        for (index, pair) in self.pairs.iter().enumerate() {
            let fail_before_second = self.fail_before_second_at == Some(index);
            match execute_insert_pair_if_absent_body(&tx, db_name, pair, fail_before_second).await {
                Ok(pair_inserted) => inserted.push(pair_inserted),
                Err(failure) => {
                    let _ = tx.rollback().await;
                    return Err(failure);
                }
            }
        }

        tx.commit()
            .await
            .map_err(|e| classify_turso_error(db_name, "failed to commit transaction", &e))?;
        Ok(inserted)
    }
}

struct CasBatchAttempt<'a, 'b> {
    conn: &'a mut turso::Connection,
    db_name: &'a str,
    guard: &'a TransactionStatement<'b>,
    statements: &'a [TransactionStatement<'b>],
}

impl WriteAttempt<bool> for CasBatchAttempt<'_, '_> {
    async fn run(&mut self, _attempt: u32) -> std::result::Result<bool, WriteAttemptFailure> {
        let db_name = self.db_name;
        let tx = turso::transaction::Transaction::new(
            &mut *self.conn,
            turso::transaction::TransactionBehavior::Immediate,
        )
        .await
        .map_err(|e| classify_turso_error(db_name, "failed to begin transaction", &e))?;

        match execute_cas_batch_body(&tx, db_name, self.guard, self.statements).await {
            Ok(applied) => {
                tx.commit().await.map_err(|e| {
                    classify_turso_error(db_name, "failed to commit transaction", &e)
                })?;
                Ok(applied)
            }
            Err(failure) => {
                let _ = tx.rollback().await;
                Err(failure)
            }
        }
    }
}

impl WriteAttemptFailure {
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Retryable(err) | Self::Deterministic(err) => err,
        }
    }
}

fn classify_turso_error(db_name: &str, action: &str, error: &turso::Error) -> WriteAttemptFailure {
    let wrapped = anyhow::anyhow!("{db_name} {action}: {error}");

    if is_retryable_turso_error(error) {
        WriteAttemptFailure::Retryable(wrapped)
    } else {
        WriteAttemptFailure::Deterministic(wrapped)
    }
}

enum CasBatchAttemptOutcome {
    Settled(bool),
    Deterministic(anyhow::Error),
}

fn cas_batch_failure_into_attempt_result(
    failure: WriteAttemptFailure,
) -> Result<CasBatchAttemptOutcome> {
    match failure {
        WriteAttemptFailure::Retryable(err) => Err(err),
        WriteAttemptFailure::Deterministic(err) => Ok(CasBatchAttemptOutcome::Deterministic(err)),
    }
}

async fn execute_cas_batch_body(
    tx: &turso::transaction::Transaction<'_>,
    db_name: &str,
    guard: &TransactionStatement<'_>,
    statements: &[TransactionStatement<'_>],
) -> std::result::Result<bool, WriteAttemptFailure> {
    let guard_rows_affected = tx
        .execute(guard.sql, guard.params.clone())
        .await
        .map_err(|e| {
            classify_turso_error(db_name, &format!("execute failed: {}", guard.sql), &e)
        })?;

    match guard_rows_affected {
        0 => return Ok(false),
        1 => {}
        n => {
            return Err(WriteAttemptFailure::Deterministic(anyhow::anyhow!(
                "{db_name} CAS guard affected {n} rows; expected 0 or 1: {}",
                guard.sql
            )));
        }
    }

    for statement in statements {
        let rows_affected = tx
            .execute(statement.sql, statement.params.clone())
            .await
            .map_err(|e| {
                classify_turso_error(db_name, &format!("execute failed: {}", statement.sql), &e)
            })?;

        if let Some(expected) = statement.expected_rows_affected {
            if rows_affected != expected {
                return Err(WriteAttemptFailure::Deterministic(anyhow::anyhow!(
                    "{db_name} statement affected {rows_affected} rows; expected {expected}: {}",
                    statement.sql
                )));
            }
        }
    }

    Ok(true)
}

struct TursoConnectionCore<M: DbSpec> {
    conn: turso::Connection,
    spec: PhantomData<fn() -> M>,
}

impl<M: DbSpec> TursoConnectionCore<M> {
    fn new(conn: turso::Connection) -> Self {
        Self {
            conn,
            spec: PhantomData,
        }
    }

    async fn run_migrations(&self) -> Result<()> {
        run_embedded_migrations(&self.conn, M::db_name(), M::migrations()).await
    }

    async fn has_pending_migrations(&self) -> Result<bool> {
        let db_name = M::db_name();
        let mut tables = self
            .conn
            .query(MIGRATIONS_TABLE_EXISTS_SQL, ())
            .await
            .map_err(|e| anyhow::anyhow!("{db_name} migration readiness query failed: {e}"))?;
        let table_exists = tables
            .next()
            .await
            .map_err(|e| anyhow::anyhow!("{db_name} migration readiness row fetch failed: {e}"))?
            .is_some();
        drop(tables);
        if !table_exists {
            return Ok(true);
        }

        let mut rows = self
            .conn
            .query(SELECT_APPLIED_MIGRATIONS_SQL, ())
            .await
            .map_err(|e| anyhow::anyhow!("{db_name} applied migration query failed: {e}"))?;
        let mut applied = Vec::new();
        while let Some(row) = rows
            .next()
            .await
            .map_err(|e| anyhow::anyhow!("{db_name} applied migration row fetch failed: {e}"))?
        {
            applied.push(
                row.get::<String>(0)
                    .map_err(|e| anyhow::anyhow!("{db_name} applied migration id invalid: {e}"))?,
            );
        }

        Ok(M::migrations()
            .iter()
            .any(|(id, _)| !applied.iter().any(|applied_id| applied_id == id)))
    }

    async fn run_migrations_serialized(&mut self) -> std::result::Result<(), WriteAttemptFailure> {
        let db_name = M::db_name();
        let tx = turso::transaction::Transaction::new(
            &mut self.conn,
            turso::transaction::TransactionBehavior::Immediate,
        )
        .await
        .map_err(|e| classify_turso_error(db_name, "failed to begin migration transaction", &e))?;

        match run_embedded_migrations(&tx, db_name, M::migrations()).await {
            Ok(()) => tx.commit().await.map_err(|e| {
                classify_turso_error(db_name, "failed to commit migration transaction", &e)
            }),
            Err(error) => {
                let _ = tx.rollback().await;
                Err(WriteAttemptFailure::Deterministic(error))
            }
        }
    }

    async fn ensure_migrations_current(&mut self) -> Result<()> {
        if !self.has_pending_migrations().await? {
            return Ok(());
        }

        let db_name = M::db_name();
        let operation_name = format!("migrate {db_name} database");
        run_with_retry_elapsed(
            MIGRATION_RETRY_POLICY,
            &operation_name,
            QUERY_RETRY_HINT,
            MigrationAttempt(self),
        )
        .await??;

        if self.has_pending_migrations().await? {
            anyhow::bail!("{db_name} schema is incomplete after running migrations");
        }

        Ok(())
    }
}

struct MigrationAttempt<'a, M: DbSpec>(&'a mut TursoConnectionCore<M>);

impl<M: DbSpec> RetryOperation<Result<()>> for MigrationAttempt<'_, M> {
    async fn run(&mut self, _attempt: u32) -> Result<Result<()>> {
        match self.0.run_migrations_serialized().await {
            Ok(()) => Ok(Ok(())),
            Err(WriteAttemptFailure::Retryable(error)) => Err(error),
            Err(WriteAttemptFailure::Deterministic(error)) => Ok(Err(error)),
        }
    }
}

fn resolve_connection_open_retry_policy<M: DbSpec>() -> RetryPolicy {
    if let Some(config) = crate::services::config::get_database_retry_config() {
        let per_db = match M::KIND {
            DatabaseKind::Local => config.local_db.as_ref(),
            DatabaseKind::AgentTrace => config.agent_trace_db.as_ref().map(|db| &db.retry),
            DatabaseKind::Auth => config.auth_db.as_ref(),
        };
        if let Some(per_db) = per_db {
            if let Some(policy) = per_db.connection_open {
                return policy;
            }
        }
    }
    CONNECTION_OPEN_RETRY_POLICY
}

fn resolve_query_retry_policy<M: DbSpec>() -> RetryPolicy {
    if let Some(config) = crate::services::config::get_database_retry_config() {
        let per_db = match M::KIND {
            DatabaseKind::Local => config.local_db.as_ref(),
            DatabaseKind::AgentTrace => config.agent_trace_db.as_ref().map(|db| &db.retry),
            DatabaseKind::Auth => config.auth_db.as_ref(),
        };
        if let Some(per_db) = per_db {
            if let Some(policy) = per_db.query {
                return policy;
            }
        }
    }
    QUERY_RETRY_POLICY
}

fn resolve_busy_timeout<M: DbSpec>() -> std::time::Duration {
    busy_timeout_from_config::<M>(crate::services::config::get_database_retry_config())
}

fn busy_timeout_from_config<M: DbSpec>(
    config: Option<&DatabaseRetryConfig>,
) -> std::time::Duration {
    if M::KIND == DatabaseKind::Auth {
        return std::time::Duration::from_millis(AUTH_DB_BUSY_TIMEOUT_MS);
    }
    agent_trace_db_millis::<M>(
        config,
        |db| db.busy_timeout_ms,
        AGENT_TRACE_DB_BUSY_TIMEOUT_MS,
    )
}

fn resolve_contention_deadline<M: DbSpec>() -> std::time::Duration {
    contention_deadline_from_config::<M>(crate::services::config::get_database_retry_config())
}

fn contention_deadline_from_config<M: DbSpec>(
    config: Option<&DatabaseRetryConfig>,
) -> std::time::Duration {
    agent_trace_db_millis::<M>(
        config,
        |db| db.contention_deadline_ms,
        AGENT_TRACE_DB_CONTENTION_DEADLINE_MS,
    )
}

fn agent_trace_db_millis<M: DbSpec>(
    config: Option<&DatabaseRetryConfig>,
    select: impl Fn(&AgentTraceDbRetryConfig) -> Option<u64>,
    default_ms: u64,
) -> std::time::Duration {
    if M::KIND != DatabaseKind::AgentTrace {
        return std::time::Duration::ZERO;
    }
    let configured = config
        .and_then(|config| config.agent_trace_db.as_ref())
        .and_then(select);
    std::time::Duration::from_millis(configured.unwrap_or(default_ms))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WriteContentionPolicy {
    db_name: &'static str,
    max_attempts: u32,
    backoff_cap: std::time::Duration,
    busy_timeout: std::time::Duration,
    contention_deadline: std::time::Duration,
}

fn write_contention_policy<M: DbSpec>() -> Option<WriteContentionPolicy> {
    if M::KIND != DatabaseKind::AgentTrace {
        return None;
    }
    Some(WriteContentionPolicy {
        db_name: M::db_name(),
        max_attempts: AGENT_TRACE_DB_WRITE_CONTENTION_MAX_ATTEMPTS,
        backoff_cap: std::time::Duration::from_millis(
            AGENT_TRACE_DB_WRITE_CONTENTION_BACKOFF_CAP_MS,
        ),
        busy_timeout: resolve_busy_timeout::<M>(),
        contention_deadline: resolve_contention_deadline::<M>(),
    })
}

fn write_contention_backoff(
    jitter: &mut impl rand::Rng,
    cap: std::time::Duration,
) -> std::time::Duration {
    let cap_ms = u64::try_from(cap.as_millis()).unwrap_or(u64::MAX);
    std::time::Duration::from_millis(jitter.gen_range(0..=cap_ms))
}

fn write_contention_retry_may_sleep(
    policy: WriteContentionPolicy,
    elapsed: std::time::Duration,
    backoff: std::time::Duration,
) -> bool {
    elapsed.saturating_add(backoff) < policy.contention_deadline
}

fn write_contention_retry_may_start_now(
    policy: WriteContentionPolicy,
    elapsed: std::time::Duration,
) -> bool {
    write_contention_retry_may_sleep(policy, elapsed, std::time::Duration::ZERO)
}

async fn run_with_write_contention_retry<T>(
    policy: WriteContentionPolicy,
    operation_name: &str,
    retry_hint: &str,
    attempt: impl WriteAttempt<T>,
) -> Result<T> {
    let mut jitter = rand::rngs::StdRng::from_entropy();
    let started_at = std::time::Instant::now();
    run_with_write_contention_retry_using(
        policy,
        &mut || write_contention_backoff(&mut jitter, policy.backoff_cap),
        &mut tokio::time::sleep,
        &mut || started_at.elapsed(),
        operation_name,
        retry_hint,
        attempt,
    )
    .await
}

async fn run_with_write_contention_retry_using<T, Sleep: std::future::Future<Output = ()>>(
    policy: WriteContentionPolicy,
    draw_backoff: &mut impl FnMut() -> std::time::Duration,
    sleep: &mut impl FnMut(std::time::Duration) -> Sleep,
    elapsed: &mut impl FnMut() -> std::time::Duration,
    operation_name: &str,
    retry_hint: &str,
    mut attempt: impl WriteAttempt<T>,
) -> Result<T> {
    let mut attempt_number = 0;

    loop {
        attempt_number += 1;

        let outcome = attempt.run(attempt_number).await;

        let error = match outcome {
            Ok(value) => return Ok(value),
            Err(WriteAttemptFailure::Deterministic(error)) => return Err(error),
            Err(WriteAttemptFailure::Retryable(error)) => error,
        };

        if attempt_number < policy.max_attempts {
            let backoff = draw_backoff();
            if write_contention_retry_may_sleep(policy, elapsed(), backoff) {
                sleep(backoff).await;

                if write_contention_retry_may_start_now(policy, elapsed()) {
                    continue;
                }
            }
        }

        return Err(contention_exhausted_error(
            policy,
            operation_name,
            attempt_number,
            elapsed(),
            &error,
            retry_hint,
        ));
    }
}

const CONTENTION_EXHAUSTED_EVENT_ID: &str = "sce.agent_trace_db.contention_exhausted";
const CONTENTION_EXHAUSTED_CAUSE: &str = "database busy (busy timeout exhausted)";

fn contention_exhausted_error(
    policy: WriteContentionPolicy,
    operation_name: &str,
    attempts: u32,
    elapsed: std::time::Duration,
    last_error: &anyhow::Error,
    retry_hint: &str,
) -> anyhow::Error {
    let busy_timeout_ms = u64::try_from(policy.busy_timeout.as_millis()).unwrap_or(u64::MAX);
    let contention_deadline_ms =
        u64::try_from(policy.contention_deadline.as_millis()).unwrap_or(u64::MAX);
    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);

    tracing::warn!(
        target: "sce",
        event_id = CONTENTION_EXHAUSTED_EVENT_ID,
        db_name = policy.db_name,
        operation = operation_name,
        attempts,
        busy_timeout_ms,
        contention_deadline_ms,
        elapsed_ms,
        cause = CONTENTION_EXHAUSTED_CAUSE,
        last_error = %last_error,
        "Agent Trace DB write contention retries exhausted"
    );

    anyhow::anyhow!(
        "Operation '{operation_name}' failed after {attempts} attempt(s) under write contention (db_name={}, operation={operation_name}, attempts={attempts}, busy_timeout_ms={busy_timeout_ms}, contention_deadline_ms={contention_deadline_ms} [no retry is scheduled past this cutoff], elapsed_ms={elapsed_ms}, cause={CONTENTION_EXHAUSTED_CAUSE}). Last error: {last_error}. Try: {retry_hint}",
        policy.db_name,
    )
}

fn apply_busy_timeout(
    conn: &turso::Connection,
    db_name: &str,
    busy_timeout: std::time::Duration,
) -> Result<()> {
    if busy_timeout.is_zero() {
        return Ok(());
    }
    conn.busy_timeout(busy_timeout)
        .map_err(|e| anyhow::anyhow!("failed to set {db_name} database busy timeout: {e}"))
}

async fn resolve_encryption_key(
    db_path: &Path,
    db_name: &str,
    access: encryption_key::CredentialAccess,
) -> Result<String> {
    let key_path = db_path.to_path_buf();
    let key_name = db_name.to_owned();
    tokio::task::spawn_blocking(move || {
        encryption_key::get_or_create_encryption_key(&key_path, &key_name, access)
    })
    .await
    .context("encryption-key resolution worker failed")?
}

pub struct TursoDb<M: DbSpec> {
    core: TursoConnectionCore<M>,
}

pub struct EncryptedTursoDb<M: DbSpec> {
    core: TursoConnectionCore<M>,
    _open_lock: fs::File,
}

pub enum ExistingDbOpen<T> {
    Missing,
    SchemaNotCurrent,
    Open(T),
}

impl<M: DbSpec> TursoDb<M> {
    pub async fn new() -> Result<Self> {
        let db = Self::open_without_migrations().await?;

        db.run_migrations()
            .await
            .with_context(|| format!("failed to run {} migrations", M::db_name()))?;

        Ok(db)
    }

    pub async fn new_at(db_path: impl AsRef<Path>) -> Result<Self> {
        let db = Self::open_without_migrations_at(db_path).await?;

        db.run_migrations()
            .await
            .with_context(|| format!("failed to run {} migrations", M::db_name()))?;

        Ok(db)
    }

    pub async fn open_without_migrations() -> Result<Self> {
        let db_name = M::db_name();
        let db_path = M::db_path().with_context(|| format!("failed to resolve {db_name} path"))?;

        Self::open_without_migrations_at(db_path).await
    }

    pub async fn open_without_migrations_at(db_path: impl AsRef<Path>) -> Result<Self> {
        Self::open_at_path(db_path.as_ref(), OpenMode::CreateIfMissing).await
    }

    pub async fn open_existing_without_migrations_at(db_path: impl AsRef<Path>) -> Result<Self> {
        Self::open_at_path(db_path.as_ref(), OpenMode::ExistingReadOnly).await
    }

    async fn open_at_path(db_path: &Path, mode: OpenMode) -> Result<Self> {
        let db_name = M::db_name();
        let db_path = db_path.to_path_buf();

        if mode == OpenMode::CreateIfMissing {
            ensure_db_parent_dir(db_name, &db_path)?;
        }
        let read_only = mode == OpenMode::ExistingReadOnly;

        let retry_policy = resolve_connection_open_retry_policy::<M>();
        let busy_timeout = resolve_busy_timeout::<M>();
        let operation_name = format!("open {db_name} database connection");

        let conn = run_with_retry_elapsed(
            retry_policy,
            &operation_name,
            CONNECTION_OPEN_RETRY_HINT,
            async |_| {
                async {
                    let path_str = db_path.to_str().ok_or_else(|| {
                        anyhow::anyhow!("invalid UTF-8 in database path: {}", db_path.display())
                    })?;
                    let db = turso::Builder::new_local(path_str)
                        .experimental_multiprocess_wal(true)
                        .read_only(read_only)
                        .build()
                        .await
                        .map_err(|e| {
                            anyhow::anyhow!(
                                "failed to open {db_name} database at {}: {e}",
                                db_path.display()
                            )
                        })?;
                    let conn = db.connect().map_err(|e| {
                        anyhow::anyhow!("failed to connect to {db_name} database: {e}")
                    })?;
                    apply_busy_timeout(&conn, db_name, busy_timeout)?;
                    Ok(conn)
                }
                .await
            },
        )
        .await?;

        Ok(Self {
            core: TursoConnectionCore::new(conn),
        })
    }

    pub async fn execute(&self, sql: &str, params: impl turso::params::IntoParams) -> Result<u64> {
        let params = turso::params::IntoParams::into_params(params).map_err(|e| {
            anyhow::anyhow!("{} parameter conversion failed: {sql}: {e}", M::db_name())
        })?;
        let operation_name = format!("execute {} database query", M::db_name());

        run_with_retry_elapsed(
            resolve_query_retry_policy::<M>(),
            &operation_name,
            QUERY_RETRY_HINT,
            async |_| {
                async {
                    self.core
                        .conn
                        .execute(sql, params.clone())
                        .await
                        .map_err(|e| anyhow::anyhow!("{} execute failed: {sql}: {e}", M::db_name()))
                }
                .await
            },
        )
        .await
    }

    pub async fn execute_idempotent_write(
        &self,
        sql: &str,
        params: impl turso::params::IntoParams,
    ) -> Result<u64> {
        let Some(policy) = write_contention_policy::<M>() else {
            return self.execute(sql, params).await;
        };
        let db_name = M::db_name();
        let params = turso::params::IntoParams::into_params(params)
            .map_err(|e| anyhow::anyhow!("{db_name} parameter conversion failed: {sql}: {e}"))?;
        let operation_name = format!("execute {db_name} database query");

        run_with_write_contention_retry(policy, &operation_name, QUERY_RETRY_HINT, async |_| {
            async {
                self.core
                    .conn
                    .execute(sql, params.clone())
                    .await
                    .map_err(|e| {
                        classify_turso_error(db_name, &format!("execute failed: {sql}"), &e)
                    })
            }
            .await
        })
        .await
    }

    pub async fn execute_transactional_insert_pairs_if_absent(
        &mut self,
        operation_name: &str,
        retry_hint: &str,
        pairs: &[InsertPairIfAbsent<'_>],
        fail_before_second_at: Option<usize>,
    ) -> Result<Vec<bool>> {
        if pairs.is_empty() {
            return Ok(Vec::new());
        }

        let attempt = InsertPairsAttempt {
            conn: &mut self.core.conn,
            db_name: M::db_name(),
            pairs,
            fail_before_second_at,
        };

        if let Some(policy) = write_contention_policy::<M>() {
            return run_with_write_contention_retry(policy, operation_name, retry_hint, attempt)
                .await;
        }

        run_with_retry_elapsed(
            resolve_query_retry_policy::<M>(),
            operation_name,
            retry_hint,
            PlainWriteAttempt(attempt),
        )
        .await
    }

    pub async fn query_map<T, F>(
        &self,
        sql: &str,
        params: impl turso::params::IntoParams,
        mut map_row: F,
    ) -> Result<Vec<T>>
    where
        F: FnMut(&turso::Row) -> Result<T>,
    {
        let params = turso::params::IntoParams::into_params(params).map_err(|e| {
            anyhow::anyhow!("{} parameter conversion failed: {sql}: {e}", M::db_name())
        })?;
        let operation_name = format!("query and fetch {} database rows", M::db_name());

        let rows = run_with_retry_elapsed(
            resolve_query_retry_policy::<M>(),
            &operation_name,
            QUERY_RETRY_HINT,
            async |_| {
                async {
                    let mut rows =
                        self.core
                            .conn
                            .query(sql, params.clone())
                            .await
                            .map_err(|e| {
                                anyhow::anyhow!("{} query failed: {sql}: {e}", M::db_name())
                            })?;
                    let mut fetched_rows = Vec::new();

                    while let Some(row) = rows.next().await.map_err(|e| {
                        anyhow::anyhow!("{} row fetch failed: {sql}: {e}", M::db_name())
                    })? {
                        fetched_rows.push(row);
                    }

                    Ok(fetched_rows)
                }
                .await
            },
        )
        .await?;

        let mut results = Vec::new();

        for row in rows {
            results.push(
                map_row(&row)
                    .with_context(|| format!("{} row mapping failed: {sql}", M::db_name()))?,
            );
        }

        Ok(results)
    }

    pub async fn execute_transactional_cas_batch(
        &mut self,
        operation_name: &str,
        retry_hint: &str,
        guard: &TransactionStatement<'_>,
        statements: &[TransactionStatement<'_>],
    ) -> Result<bool> {
        let db_name = M::db_name();

        let attempt = CasBatchAttempt {
            conn: &mut self.core.conn,
            db_name,
            guard,
            statements,
        };

        if let Some(policy) = write_contention_policy::<M>() {
            return run_with_write_contention_retry(policy, operation_name, retry_hint, attempt)
                .await;
        }

        let outcome = run_with_retry_elapsed(
            resolve_query_retry_policy::<M>(),
            operation_name,
            retry_hint,
            CasPlainAttempt(attempt),
        )
        .await?;

        match outcome {
            CasBatchAttemptOutcome::Settled(applied) => Ok(applied),
            CasBatchAttemptOutcome::Deterministic(err) => Err(err),
        }
    }

    pub async fn run_migrations(&self) -> Result<()> {
        self.core.run_migrations().await
    }

    pub async fn passive_checkpoint(&self) -> Result<()> {
        let operation_name = format!("checkpoint {} database WAL", M::db_name());

        run_with_retry_elapsed(
            resolve_query_retry_policy::<M>(),
            &operation_name,
            QUERY_RETRY_HINT,
            async |_| {
                async {
                    let mut rows = self
                        .core
                        .conn
                        .query("PRAGMA wal_checkpoint(PASSIVE)", ())
                        .await
                        .map_err(|e| {
                            anyhow::anyhow!("{} WAL checkpoint failed: {e}", M::db_name())
                        })?;

                    while rows
                        .next()
                        .await
                        .map_err(|e| {
                            anyhow::anyhow!("{} WAL checkpoint row fetch failed: {e}", M::db_name())
                        })?
                        .is_some()
                    {}

                    Ok(())
                }
                .await
            },
        )
        .await
    }

    pub async fn migration_metadata_problems(&self) -> Result<Vec<String>> {
        let migration_table_exists = self.query_map(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = '__sce_migrations' LIMIT 1",
            (),
            |row| row.get::<String>(0).map_err(Into::into),
        ).await?;

        if migration_table_exists.is_empty() {
            return Ok(vec![String::from("missing migration metadata table")]);
        }

        let applied_ids = self
            .query_map(
                "SELECT id FROM __sce_migrations ORDER BY id ASC",
                (),
                |row| row.get::<String>(0).map_err(Into::into),
            )
            .await?;
        let expected_ids = M::migrations()
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        let mut problems = Vec::new();

        if applied_ids.len() != expected_ids.len() {
            problems.push(format!(
                "expected {} applied migrations, found {}",
                expected_ids.len(),
                applied_ids.len()
            ));
        }

        let missing_ids = expected_ids
            .iter()
            .copied()
            .filter(|id| !applied_ids.iter().any(|applied_id| applied_id == id))
            .collect::<Vec<_>>();
        if !missing_ids.is_empty() {
            problems.push(format!("missing migrations {}", missing_ids.join(", ")));
        }

        let unexpected_ids = applied_ids
            .iter()
            .filter(|applied_id| !expected_ids.iter().any(|id| id == &applied_id.as_str()))
            .map(String::as_str)
            .collect::<Vec<_>>();
        if !unexpected_ids.is_empty() {
            problems.push(format!(
                "unexpected migrations {}",
                unexpected_ids.join(", ")
            ));
        }

        Ok(problems)
    }

    pub async fn ensure_schema_ready(&self, setup_guidance: &str) -> Result<()> {
        let problems = self.migration_metadata_problems().await?;

        if problems.is_empty() {
            return Ok(());
        }

        anyhow::bail!(
            "{} schema is not initialized or is incomplete: {}. {setup_guidance}",
            M::db_name(),
            problems.join(", ")
        )
    }
}

impl<M: DbSpec> EncryptedTursoDb<M> {
    pub async fn new() -> Result<Self> {
        let db_name = M::db_name();
        let db_path = M::db_path().with_context(|| format!("failed to resolve {db_name} path"))?;
        let encryption_key = resolve_encryption_key(
            &db_path,
            db_name,
            encryption_key::CredentialAccess::Interactive,
        )
        .await?;
        ensure_db_parent_dir(db_name, &db_path)?;
        let open_lock = open_lock::open_lock_file(&db_path, true)?
            .ok_or_else(|| anyhow::anyhow!("failed to create {db_name} database file"))?;
        Box::pin(Self::open_locked(db_path, encryption_key, open_lock)).await
    }

    pub async fn open_existing_at(
        db_path: impl AsRef<Path>,
        access: encryption_key::CredentialAccess,
    ) -> Result<Option<Self>> {
        let db_path = db_path.as_ref().to_path_buf();
        let Some(open_lock) = open_lock::open_lock_file(&db_path, false)? else {
            return Ok(None);
        };
        let encryption_key = resolve_encryption_key(&db_path, M::db_name(), access).await?;
        Box::pin(Self::open_locked(db_path, encryption_key, open_lock))
            .await
            .map(Some)
    }

    pub async fn open_existing_current_at(
        db_path: impl AsRef<Path>,
        access: encryption_key::CredentialAccess,
    ) -> Result<ExistingDbOpen<Self>> {
        let db_name = M::db_name();
        let db_path = db_path.as_ref();
        let Some(open_lock) = open_lock::open_lock_file(db_path, false)? else {
            return Ok(ExistingDbOpen::Missing);
        };
        let encryption_key = resolve_encryption_key(db_path, db_name, access).await?;
        let db = Box::pin(Self::connect_with_retry(
            db_path,
            &encryption_key,
            open_lock,
        ))
        .await?;
        if db
            .core
            .has_pending_migrations()
            .await
            .with_context(|| format!("failed to check {db_name} schema readiness"))?
        {
            return Ok(ExistingDbOpen::SchemaNotCurrent);
        }
        Ok(ExistingDbOpen::Open(db))
    }

    async fn open_locked(
        db_path: PathBuf,
        encryption_key: String,
        open_lock: fs::File,
    ) -> Result<Self> {
        let db_name = M::db_name();
        let mut db = Box::pin(Self::connect_with_retry(
            &db_path,
            &encryption_key,
            open_lock,
        ))
        .await?;

        db.core
            .ensure_migrations_current()
            .await
            .with_context(|| format!("failed to run {db_name} migrations"))?;

        Ok(db)
    }

    async fn connect_with_retry(
        db_path: &Path,
        encryption_key: &str,
        open_lock: fs::File,
    ) -> Result<Self> {
        let db_name = M::db_name();
        let retry_policy = resolve_connection_open_retry_policy::<M>();
        let busy_timeout = resolve_busy_timeout::<M>();
        let operation_name = format!("open encrypted {db_name} database connection");

        let last_attempt_locked = AtomicBool::new(false);

        let conn = run_with_retry_elapsed(
            retry_policy,
            &operation_name,
            CONNECTION_OPEN_RETRY_HINT,
            |_| async {
                let attempt =
                    Self::connect_locked(db_path, encryption_key, &open_lock, busy_timeout).await;
                last_attempt_locked.store(
                    attempt.as_ref().is_err_and(is_database_lock_conflict),
                    Ordering::Relaxed,
                );
                attempt
            },
        )
        .await
        .map_err(|error| {
            if last_attempt_locked.load(Ordering::Relaxed) {
                anyhow::Error::new(DatabaseLocked { db_name }).context(format!("{error:#}"))
            } else {
                error
            }
        })?;

        Ok(Self {
            core: TursoConnectionCore::new(conn),
            _open_lock: open_lock,
        })
    }

    async fn connect_locked(
        db_path: &Path,
        encryption_key: &str,
        open_lock: &fs::File,
        busy_timeout: std::time::Duration,
    ) -> Result<turso::Connection> {
        let db_name = M::db_name();
        open_lock::lock_shared(open_lock, db_name, db_path)?;
        let _cold_open = open_lock::lock_cold_open(db_path, db_name).await?;
        let path_str = db_path.to_str().ok_or_else(|| {
            anyhow::anyhow!("invalid UTF-8 in database path: {}", db_path.display())
        })?;

        let encryption_opts = turso::EncryptionOpts {
            hexkey: encryption_key.to_owned(),
            cipher: ENCRYPTION_CIPHER_AEGIS256.to_string(),
        };

        let db = turso::Builder::new_local(path_str)
            .experimental_multiprocess_wal(true)
            .experimental_encryption(true)
            .with_encryption(encryption_opts)
            .build()
            .await
            .map_err(|e| {
                turso_open_error(&e, format!(
                    "failed to open encrypted {db_name} database at {} with cipher {ENCRYPTION_CIPHER_AEGIS256}. Try: verify the credential store encryption key is valid and that local Turso encryption support is available: {e}",
                    db_path.display()
                ))
            })?;

        let conn = db.connect().map_err(|e| {
            turso_open_error(
                &e,
                format!("failed to connect to encrypted {db_name} database: {e}"),
            )
        })?;
        apply_busy_timeout(&conn, db_name, busy_timeout)?;
        Ok(conn)
    }

    pub async fn execute(&self, sql: &str, params: impl turso::params::IntoParams) -> Result<u64> {
        let params = turso::params::IntoParams::into_params(params).map_err(|e| {
            anyhow::anyhow!("{} parameter conversion failed: {sql}: {e}", M::db_name())
        })?;
        let operation_name = format!("execute encrypted {} database query", M::db_name());

        run_with_retry_elapsed(
            resolve_query_retry_policy::<M>(),
            &operation_name,
            QUERY_RETRY_HINT,
            async |_| {
                async {
                    self.core
                        .conn
                        .execute(sql, params.clone())
                        .await
                        .map_err(|e| anyhow::anyhow!("{} execute failed: {sql}: {e}", M::db_name()))
                }
                .await
            },
        )
        .await
    }

    pub async fn query_map<T, F>(
        &self,
        sql: &str,
        params: impl turso::params::IntoParams,
        mut map_row: F,
    ) -> Result<Vec<T>>
    where
        F: FnMut(&turso::Row) -> Result<T>,
    {
        let params = turso::params::IntoParams::into_params(params).map_err(|e| {
            anyhow::anyhow!("{} parameter conversion failed: {sql}: {e}", M::db_name())
        })?;
        let operation_name = format!("query and fetch encrypted {} database rows", M::db_name());

        let rows = run_with_retry_elapsed(
            resolve_query_retry_policy::<M>(),
            &operation_name,
            QUERY_RETRY_HINT,
            async |_| {
                async {
                    let mut rows =
                        self.core
                            .conn
                            .query(sql, params.clone())
                            .await
                            .map_err(|e| {
                                anyhow::anyhow!("{} query failed: {sql}: {e}", M::db_name())
                            })?;
                    let mut fetched_rows = Vec::new();

                    while let Some(row) = rows.next().await.map_err(|e| {
                        anyhow::anyhow!("{} row fetch failed: {sql}: {e}", M::db_name())
                    })? {
                        fetched_rows.push(row);
                    }

                    Ok(fetched_rows)
                }
                .await
            },
        )
        .await?;

        let mut results = Vec::new();

        for row in rows {
            results.push(
                map_row(&row)
                    .with_context(|| format!("{} row mapping failed: {sql}", M::db_name()))?,
            );
        }

        Ok(results)
    }
}

#[cfg(test)]
mod transaction_cancellation_tests;

#[cfg(test)]
mod database_kind_tests {
    use std::time::Duration;

    use super::{busy_timeout_from_config, write_contention_policy, DatabaseKind, DbSpec};
    use crate::services::{
        agent_trace_db::repository::RepositoryAgentTraceDbSpec, auth_db::AuthDbSpec,
        local_db::LocalDbSpec,
    };

    #[test]
    fn database_kinds_match_their_specs() {
        assert_eq!(LocalDbSpec::KIND, DatabaseKind::Local);
        assert_eq!(RepositoryAgentTraceDbSpec::KIND, DatabaseKind::AgentTrace);
        assert_eq!(AuthDbSpec::KIND, DatabaseKind::Auth);
    }

    #[test]
    fn contention_policy_is_agent_trace_only() {
        assert!(write_contention_policy::<RepositoryAgentTraceDbSpec>().is_some());
        assert!(write_contention_policy::<LocalDbSpec>().is_none());
        assert!(write_contention_policy::<AuthDbSpec>().is_none());
        assert_eq!(
            busy_timeout_from_config::<LocalDbSpec>(None),
            Duration::ZERO
        );
        assert_eq!(
            busy_timeout_from_config::<AuthDbSpec>(None),
            Duration::from_secs(1)
        );
        assert_eq!(
            busy_timeout_from_config::<RepositoryAgentTraceDbSpec>(None),
            Duration::from_secs(1)
        );
    }
}

#[cfg(test)]
mod write_contention_eligibility_tests {
    use std::time::Duration;

    use super::{
        write_contention_retry_may_sleep, write_contention_retry_may_start_now,
        WriteContentionPolicy,
    };

    #[tokio::test]
    async fn write_contention_retries_only_with_attempts_and_time_remaining() {
        use std::future::ready;

        use super::{run_with_write_contention_retry_using, WriteAttemptFailure};

        let policy = WriteContentionPolicy {
            db_name: "agent_trace_db",
            max_attempts: 2,
            backoff_cap: Duration::from_millis(100),
            busy_timeout: Duration::from_secs(1),
            contention_deadline: Duration::from_millis(2250),
        };
        let backoff = Duration::from_millis(50);

        #[derive(Clone, Copy, Debug)]
        enum Case {
            Success,
            RetryOnce,
            Invalid,
            Exhausted,
            AtDeadline,
            Oversleep,
        }
        use Case::{AtDeadline, Exhausted, Invalid, Oversleep, RetryOnce, Success};

        for (case, before_ms, after_ms, expected_attempts, expected_sleeps) in [
            (Success, 0, 0, 1, 0),
            (RetryOnce, 0, 50, 2, 1),
            (Invalid, 0, 0, 1, 0),
            (Exhausted, 0, 50, 2, 1),
            (AtDeadline, 2200, 2250, 1, 0),
            (Oversleep, 2100, 2250, 1, 1),
        ] {
            let mut attempts = Vec::new();
            let mut sleeps = Vec::new();
            let elapsed = std::cell::Cell::new(Duration::from_millis(before_ms));
            let result = run_with_write_contention_retry_using(
                policy,
                &mut || backoff,
                &mut |delay| {
                    sleeps.push(delay);
                    elapsed.set(Duration::from_millis(after_ms));
                    ready(())
                },
                &mut || elapsed.get(),
                "test_write",
                "retry",
                |attempt| {
                    attempts.push(attempt);
                    ready(match (case, attempt) {
                        (Success, 1) | (RetryOnce, 2) => Ok(42),
                        (Invalid, _) => Err(WriteAttemptFailure::Deterministic(anyhow::anyhow!(
                            "invalid"
                        ))),
                        _ => Err(WriteAttemptFailure::Retryable(anyhow::anyhow!("busy"))),
                    })
                },
            )
            .await;

            let expected = (1..=expected_attempts).collect::<Vec<_>>();
            assert_eq!(attempts, expected, "{case:?}");
            assert_eq!(sleeps, vec![backoff; expected_sleeps], "{case:?}");
            match case {
                Success | RetryOnce => assert_eq!(result.unwrap(), 42, "{case:?}"),
                Invalid => assert_eq!(result.unwrap_err().to_string(), "invalid"),
                Exhausted | AtDeadline | Oversleep => {
                    let error = result.unwrap_err().to_string();
                    assert!(
                        error.contains("under write contention"),
                        "{case:?}: {error}"
                    );
                }
            }
        }
    }

    #[test]
    fn retry_eligibility_depends_only_on_backoff_ending_before_deadline() {
        let policy = WriteContentionPolicy {
            db_name: "agent_trace_db",
            max_attempts: 3,
            backoff_cap: Duration::from_millis(100),
            busy_timeout: Duration::from_secs(1),
            contention_deadline: Duration::from_millis(2250),
        };

        for (elapsed_ms, backoff_ms, expected) in [
            (1185, 100, true),
            (2200, 100, false),
            (2250, 0, false),
            (2249, 0, true),
        ] {
            let elapsed = Duration::from_millis(elapsed_ms);
            let backoff = Duration::from_millis(backoff_ms);
            assert_eq!(
                write_contention_retry_may_sleep(policy, elapsed, backoff),
                expected,
                "elapsed={elapsed_ms}ms backoff={backoff_ms}ms"
            );
        }

        assert!(write_contention_retry_may_start_now(
            policy,
            Duration::from_millis(2249)
        ));
        assert!(!write_contention_retry_may_start_now(
            policy,
            Duration::from_millis(2250)
        ));
    }
}
