use std::path::Path;
use std::time::Duration;

use super::repository::RepositoryAgentTraceDb;
use super::{InsertMessageInsert, InsertPartInsert, MessageRole, PartType};

pub(crate) fn message(id: &str) -> InsertMessageInsert {
    InsertMessageInsert {
        session_id: "session".to_string(),
        message_id: id.to_string(),
        role: MessageRole::User,
        generated_at_unix_ms: 1,
    }
}

pub(crate) fn part(id: &str) -> InsertPartInsert {
    InsertPartInsert {
        part_type: PartType::Text,
        text: "text".to_string(),
        session_id: "session".to_string(),
        message_id: id.to_string(),
        generated_at_unix_ms: 1,
        tool_call_id: None,
        agent_id: None,
        agent_type: None,
    }
}

async fn count(db: &RepositoryAgentTraceDb, table: &str, id: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {table} WHERE message_id = ?1");
    db.query_map(&sql, (id.to_string(),), |row| {
        row.get::<i64>(0).map_err(Into::into)
    })
    .await
    .unwrap()[0]
}

pub(crate) async fn pair_counts(db: &RepositoryAgentTraceDb, id: &str) -> (i64, i64) {
    (
        count(db, "messages", id).await,
        count(db, "parts", id).await,
    )
}

pub(crate) async fn open(path: &Path) -> RepositoryAgentTraceDb {
    RepositoryAgentTraceDb::new_at(path).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_contention_retries_whole_transaction_once_and_persists_one_pair() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-trace.db");
    let mut writer = open(&path).await;
    let holder = open(&path).await;

    holder.execute("BEGIN IMMEDIATE", ()).await.unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1300)).await;
        holder.execute("COMMIT", ()).await.unwrap();
    });

    let inserted = writer
        .insert_conversation_event(message("contended"), part("contended"))
        .await
        .unwrap();
    release.await.unwrap();

    assert!(inserted);
    assert_eq!(pair_counts(&writer, "contended").await, (1, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_contention_exhausts_bounded_attempts_without_persisting_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-trace.db");
    let mut writer = open(&path).await;
    let holder = open(&path).await;

    holder.execute("BEGIN IMMEDIATE", ()).await.unwrap();
    let error = writer
        .insert_conversation_event(message("exhausted"), part("exhausted"))
        .await
        .unwrap_err()
        .to_string();
    holder.execute("COMMIT", ()).await.unwrap();

    assert!(error.contains("attempts=2"), "{error}");
    assert!(error.contains("under write contention"), "{error}");
    assert_eq!(pair_counts(&writer, "exhausted").await, (0, 0));
    assert!(writer
        .insert_conversation_event(message("after"), part("after"))
        .await
        .unwrap());
}

#[tokio::test]
async fn conversation_event_replay_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir.path().join("agent-trace.db")).await;

    assert!(db
        .insert_conversation_event(message("replayed"), part("replayed"))
        .await
        .unwrap());
    assert!(!db
        .insert_conversation_event(message("replayed"), part("replayed"))
        .await
        .unwrap());

    assert_eq!(pair_counts(&db, "replayed").await, (1, 1));
}

#[tokio::test]
async fn conversation_event_failure_before_part_rolls_back_message() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir.path().join("agent-trace.db")).await;

    super::insert_conversation_events_with(
        &mut db,
        vec![(message("failed"), part("failed"))],
        Some(0),
    )
    .await
    .unwrap_err();

    assert_eq!(pair_counts(&db, "failed").await, (0, 0));
    assert!(db
        .insert_conversation_event(message("failed"), part("failed"))
        .await
        .unwrap());
}

#[tokio::test]
async fn conversation_event_rejects_part_of_another_message() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir.path().join("agent-trace.db")).await;

    let error = db
        .insert_conversation_event(message("owner"), part("other"))
        .await
        .unwrap_err();

    assert!(error.to_string().contains("does not belong"), "{error}");
    assert_eq!(pair_counts(&db, "owner").await, (0, 0));
    assert_eq!(pair_counts(&db, "other").await, (0, 0));
}

fn events(ids: &[&str]) -> Vec<(InsertMessageInsert, InsertPartInsert)> {
    ids.iter().map(|id| (message(id), part(id))).collect()
}

#[tokio::test]
async fn conversation_event_list_mid_list_failure_rolls_back_every_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir.path().join("agent-trace.db")).await;

    super::insert_conversation_events_with(&mut db, events(&["a", "b", "c"]), Some(1))
        .await
        .unwrap_err();

    for id in ["a", "b", "c"] {
        assert_eq!(pair_counts(&db, id).await, (0, 0), "{id}");
    }
}

#[tokio::test]
async fn conversation_event_list_inserts_only_absent_events_and_replay_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir.path().join("agent-trace.db")).await;
    db.insert_conversation_event(message("b"), part("b"))
        .await
        .unwrap();

    let first = db
        .insert_conversation_events(events(&["a", "b", "c"]))
        .await
        .unwrap();
    let replay = db
        .insert_conversation_events(events(&["a", "b", "c"]))
        .await
        .unwrap();

    assert_eq!(first, [true, false, true]);
    assert_eq!(replay, [false, false, false]);
    for id in ["a", "b", "c"] {
        assert_eq!(pair_counts(&db, id).await, (1, 1), "{id}");
    }
}
