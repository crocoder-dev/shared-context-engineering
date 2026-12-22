use super::repository::RepositoryAgentTraceDb;
use super::{
    AgentObservation, AgentObservationPayload, ClaudeSessionStartLocal, ClaudeSubagentStopLocal,
};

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
                    local: ClaudeSessionStartLocal::default(),
                },
            ),
            r#"{"type":"claude_session_start","model_id":"claude/claude-opus-5-5","source":"startup"}"#,
        ),
        (
            observation(
                Some("agent-9"),
                0,
                AgentObservationPayload::ClaudeSubagentStop {
                    agent_type: None,
                    local: ClaudeSubagentStopLocal::default(),
                },
            ),
            r#"{"type":"claude_subagent_stop"}"#,
        ),
    ];
    for (input, _) in &cases {
        db.insert_agent_observation(input.clone())
            .await
            .expect("insert agent observation");
    }
    let negative_time = observation(None, -1, cases[0].0.payload.clone());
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

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use super::{ClaudeModelUsageCounters, ClaudeModelUsageInsert, ClaudeModelUsageSnapshot};

#[derive(Clone, Debug, Eq, PartialEq)]
enum UsageResolution {
    Authoritative {
        counters: ClaudeModelUsageCounters,
        iterations: Option<Vec<ClaudeModelUsageCounters>>,
    },
    Conflicted,
}

fn counters_dominate(a: &ClaudeModelUsageCounters, b: &ClaudeModelUsageCounters) -> bool {
    let pairs = [
        (a.input_tokens, b.input_tokens),
        (a.output_tokens, b.output_tokens),
        (a.cache_read_input_tokens, b.cache_read_input_tokens),
        (a.cache_creation_input_tokens, b.cache_creation_input_tokens),
        (
            a.cache_creation_5m_input_tokens,
            b.cache_creation_5m_input_tokens,
        ),
        (
            a.cache_creation_1h_input_tokens,
            b.cache_creation_1h_input_tokens,
        ),
    ];
    pairs.into_iter().all(|(a, b)| match (a, b) {
        (_, None) => true,
        (Some(a), Some(b)) => a >= b,
        (None, Some(_)) => false,
    })
}

fn snapshot_dominates(a: &ClaudeModelUsageSnapshot, b: &ClaudeModelUsageSnapshot) -> bool {
    let iterations_dominate = match (&a.iterations, &b.iterations) {
        (_, None) => true,
        (Some(a), Some(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| counters_dominate(a, b))
        }
        (None, Some(_)) => false,
    };
    iterations_dominate && counters_dominate(&a.counters, &b.counters)
}

fn present_values_agree<'a>(values: impl Iterator<Item = Option<&'a String>>) -> bool {
    let mut present = values.flatten();
    present
        .next()
        .is_none_or(|first| present.all(|value| value == first))
}

fn resolve_invocation(snapshots: &[&ClaudeModelUsageSnapshot]) -> UsageResolution {
    let has_final = snapshots.iter().any(|s| s.stop_reason.is_some());
    let candidates = snapshots
        .iter()
        .filter(|candidate| !has_final || candidate.stop_reason.is_some())
        .filter(|candidate| {
            snapshots
                .iter()
                .all(|other| snapshot_dominates(candidate, other))
        })
        .collect::<Vec<_>>();
    let Some(first) = candidates.first() else {
        return UsageResolution::Conflicted;
    };
    let identities_agree = present_values_agree(candidates.iter().map(|s| s.request_id.as_ref()))
        && present_values_agree(candidates.iter().map(|s| s.model_id.as_ref()))
        && present_values_agree(candidates.iter().map(|s| s.stop_reason.as_ref()));
    if !identities_agree {
        return UsageResolution::Conflicted;
    }
    UsageResolution::Authoritative {
        counters: first.counters.clone(),
        iterations: first.iterations.clone(),
    }
}

fn resolve_authoritative_usage(
    snapshots: &[ClaudeModelUsageSnapshot],
) -> BTreeMap<String, UsageResolution> {
    let mut by_invocation = BTreeMap::<&str, Vec<&ClaudeModelUsageSnapshot>>::new();
    for snapshot in snapshots {
        by_invocation
            .entry(snapshot.message_id.as_str())
            .or_default()
            .push(snapshot);
    }
    by_invocation
        .into_iter()
        .map(|(message_id, group)| (message_id.to_string(), resolve_invocation(&group)))
        .collect()
}

fn permutations<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut all = Vec::new();
    for index in 0..items.len() {
        let mut rest = items.to_vec();
        let head = rest.remove(index);
        for mut tail in permutations(&rest) {
            tail.insert(0, head.clone());
            all.push(tail);
        }
    }
    all
}

fn resolve_every_permutation(snapshots: &[ClaudeModelUsageSnapshot]) -> UsageResolution {
    let resolutions = permutations(snapshots)
        .iter()
        .map(|order| resolve_authoritative_usage(order))
        .collect::<Vec<_>>();
    assert!(
        resolutions.windows(2).all(|pair| pair[0] == pair[1]),
        "resolution depends on row order: {resolutions:?}"
    );
    let mut resolved = resolutions.into_iter().next().expect("one permutation");
    assert_eq!(resolved.len(), 1, "fixture holds one invocation");
    resolved.pop_first().expect("one invocation").1
}

fn counters(input: u64, output: u64) -> ClaudeModelUsageCounters {
    ClaudeModelUsageCounters {
        input_tokens: Some(input),
        output_tokens: Some(output),
        ..ClaudeModelUsageCounters::default()
    }
}

fn with_cache(read: u64, creation: u64) -> ClaudeModelUsageCounters {
    ClaudeModelUsageCounters {
        cache_read_input_tokens: Some(read),
        cache_creation_input_tokens: Some(creation),
        ..counters(10, 50)
    }
}

fn usage(
    message_id: &str,
    stop_reason: Option<&str>,
    counters: ClaudeModelUsageCounters,
) -> ClaudeModelUsageSnapshot {
    ClaudeModelUsageSnapshot {
        message_id: message_id.to_string(),
        request_id: Some(format!("req_{message_id}")),
        model_id: Some(String::from("claude/claude-opus-5-5")),
        stop_reason: stop_reason.map(str::to_string),
        counters,
        iterations: None,
    }
}

fn authoritative(counters: ClaudeModelUsageCounters) -> UsageResolution {
    UsageResolution::Authoritative {
        counters,
        iterations: None,
    }
}

fn usage_insert(
    session_id: &str,
    agent_id: Option<&str>,
    observed_at_ms: i64,
    snapshot: &ClaudeModelUsageSnapshot,
) -> ClaudeModelUsageInsert {
    ClaudeModelUsageInsert {
        session_id: session_id.to_string(),
        agent_id: agent_id.map(str::to_string),
        observed_at_ms,
        snapshot: snapshot.clone(),
    }
}

type StoredRow = (String, String, Option<String>, i64, String);

async fn stored_rows(db: &RepositoryAgentTraceDb) -> Vec<StoredRow> {
    db.query_map(
        "SELECT observation_id, session_id, agent_id, observed_at_ms, payload FROM agent_observations ORDER BY id ASC",
        (),
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    )
    .await
    .expect("agent_observations rows")
}

async fn stored_usage_payloads(db: &RepositoryAgentTraceDb) -> Vec<ClaudeModelUsageSnapshot> {
    db.query_map("SELECT payload FROM agent_observations", (), |row| {
        let payload: String = row.get(0)?;
        Ok(serde_json::from_str::<AgentObservationPayload>(&payload)?)
    })
    .await
    .expect("agent_observations payloads")
    .into_iter()
    .filter_map(|payload| match payload {
        AgentObservationPayload::ClaudeModelUsage(snapshot) => Some(snapshot),
        _ => None,
    })
    .collect()
}

async fn usage_db(dir: &tempfile::TempDir) -> RepositoryAgentTraceDb {
    RepositoryAgentTraceDb::new_at(dir.path().join("agent-trace.db"))
        .await
        .expect("repository database")
}

fn expected_usage_id(payload: &str) -> String {
    let hex = Sha256::digest(payload.as_bytes())
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        });
    format!("claude-usage-{hex}")
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_model_usage_payload_round_trips_with_absent_measurements_omitted() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;

    let full = ClaudeModelUsageSnapshot {
        message_id: String::from("msg_full"),
        request_id: Some(String::from("req_1")),
        model_id: Some(String::from("claude/claude-opus-5-5")),
        stop_reason: Some(String::from("end_turn")),
        counters: ClaudeModelUsageCounters {
            input_tokens: Some(3),
            output_tokens: Some(420),
            cache_read_input_tokens: Some(9_000),
            cache_creation_input_tokens: Some(700),
            cache_creation_5m_input_tokens: Some(0),
            cache_creation_1h_input_tokens: Some(700),
        },
        iterations: Some(vec![ClaudeModelUsageCounters {
            input_tokens: Some(3),
            output_tokens: Some(420),
            cache_read_input_tokens: Some(9_000),
            cache_creation_input_tokens: Some(700),
            cache_creation_5m_input_tokens: None,
            cache_creation_1h_input_tokens: None,
        }]),
    };
    let minimal = ClaudeModelUsageSnapshot {
        message_id: String::from("msg_minimal"),
        request_id: None,
        model_id: None,
        stop_reason: None,
        counters: ClaudeModelUsageCounters::default(),
        iterations: None,
    };
    let empty_iterations = ClaudeModelUsageSnapshot {
        message_id: String::from("msg_empty_iterations"),
        iterations: Some(Vec::new()),
        counters: ClaudeModelUsageCounters {
            output_tokens: Some(0),
            ..ClaudeModelUsageCounters::default()
        },
        ..minimal.clone()
    };
    let cases = [
        (
            full,
            r#"{"type":"claude_model_usage","message_id":"msg_full","request_id":"req_1","model_id":"claude/claude-opus-5-5","stop_reason":"end_turn","input_tokens":3,"output_tokens":420,"cache_read_input_tokens":9000,"cache_creation_input_tokens":700,"cache_creation_5m_input_tokens":0,"cache_creation_1h_input_tokens":700,"iterations":[{"input_tokens":3,"output_tokens":420,"cache_read_input_tokens":9000,"cache_creation_input_tokens":700}]}"#,
        ),
        (
            minimal,
            r#"{"type":"claude_model_usage","message_id":"msg_minimal"}"#,
        ),
        (
            empty_iterations,
            r#"{"type":"claude_model_usage","message_id":"msg_empty_iterations","output_tokens":0,"iterations":[]}"#,
        ),
    ];

    let inserts = cases
        .iter()
        .map(|(snapshot, _)| usage_insert("cc_session-a", None, 10, snapshot))
        .collect();
    assert_eq!(
        db.insert_claude_model_usage_snapshots(inserts)
            .await
            .expect("insert usage"),
        3
    );

    let rows = stored_rows(&db).await;
    assert_eq!(rows.len(), cases.len());
    for ((observation_id, _, _, _, payload), (snapshot, expected_json)) in rows.iter().zip(&cases) {
        assert_eq!(payload, expected_json);
        assert_eq!(observation_id, &expected_usage_id(expected_json));
        assert_eq!(
            serde_json::from_str::<AgentObservationPayload>(payload).expect("decode payload"),
            AgentObservationPayload::ClaudeModelUsage(snapshot.clone())
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_model_usage_copies_share_one_row_whichever_is_inserted_first() {
    let snapshot = usage("msg_copied", Some("end_turn"), with_cache(100, 20));
    let original = usage_insert("cc_session-original", None, 10, &snapshot);
    let copy = usage_insert("cc_session-copy", Some("agent-fork"), 99, &snapshot);

    let mut stored = Vec::new();
    for (first, second) in [
        (original.clone(), copy.clone()),
        (copy.clone(), original.clone()),
    ] {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = usage_db(&dir).await;
        let first_session = first.session_id.clone();
        let first_agent = first.agent_id.clone();
        let first_time = first.observed_at_ms;

        assert_eq!(
            db.insert_claude_model_usage_snapshots(vec![first])
                .await
                .expect("first insert"),
            1
        );
        assert_eq!(
            db.insert_claude_model_usage_snapshots(vec![second])
                .await
                .expect("second insert"),
            0
        );

        let rows = stored_rows(&db).await;
        assert_eq!(rows.len(), 1);
        let (observation_id, session_id, agent_id, observed_at_ms, payload) = &rows[0];
        assert_eq!(session_id, &first_session);
        assert_eq!(agent_id, &first_agent);
        assert_eq!(*observed_at_ms, first_time);
        stored.push((observation_id.clone(), payload.clone()));
    }
    assert_eq!(stored[0], stored[1]);
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_model_usage_insert_is_idempotent_and_append_only() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;

    db.insert_agent_observation(observation(
        None,
        5,
        AgentObservationPayload::ClaudeSessionEnd {
            reason: String::from("clear"),
            prompt_id: None,
        },
    ))
    .await
    .expect("insert lifecycle observation");

    let in_progress = usage("msg_progressive", None, counters(10, 3));
    let streamed = (0..400)
        .map(|index| {
            usage(
                &format!("msg_{index}"),
                Some("end_turn"),
                counters(index, 1),
            )
        })
        .collect::<Vec<_>>();
    let mut batch = vec![usage_insert("cc_session-a", None, 10, &in_progress)];
    batch.extend(
        streamed
            .iter()
            .map(|snapshot| usage_insert("cc_session-a", None, 10, snapshot)),
    );
    batch.push(usage_insert("cc_session-a", None, 10, &streamed[0]));

    assert_eq!(
        db.insert_claude_model_usage_snapshots(batch.clone())
            .await
            .expect("first insert"),
        401
    );
    let before = stored_rows(&db).await;
    assert_eq!(before.len(), 402);

    assert_eq!(
        db.insert_claude_model_usage_snapshots(batch)
            .await
            .expect("replay"),
        0
    );
    assert_eq!(stored_rows(&db).await, before);

    let final_snapshot = usage("msg_progressive", Some("end_turn"), counters(10, 120));
    assert_eq!(
        db.insert_claude_model_usage_snapshots(vec![
            usage_insert("cc_session-a", None, 20, &in_progress),
            usage_insert("cc_session-a", None, 20, &final_snapshot),
        ])
        .await
        .expect("new snapshot"),
        1
    );
    let after = stored_rows(&db).await;
    assert_eq!(after.len(), 403);
    assert_eq!(&after[..before.len()], &before[..]);

    let lifecycle_id = uuid::Uuid::parse_str(&after[0].0).expect("lifecycle UUID");
    assert_eq!(lifecycle_id.get_version_num(), 7);
    assert!(after[1..]
        .iter()
        .all(|(id, ..)| id.starts_with("claude-usage-") && uuid::Uuid::parse_str(id).is_err()));
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_model_usage_concurrent_inserts_store_one_row_per_id() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("agent-trace.db");
    drop(
        RepositoryAgentTraceDb::new_at(&path)
            .await
            .expect("repository database"),
    );
    let snapshots = (0..200)
        .map(|index| {
            usage(
                &format!("msg_{index}"),
                Some("end_turn"),
                counters(1, index),
            )
        })
        .collect::<Vec<_>>();

    let writers = (0..4)
        .map(|writer| {
            let path = path.clone();
            let inserts = snapshots
                .iter()
                .map(|snapshot| {
                    usage_insert(&format!("cc_session-{writer}"), None, writer, snapshot)
                })
                .collect::<Vec<_>>();
            tokio::spawn(async move {
                let db = RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(&path)
                    .await
                    .expect("independent handle");
                db.insert_claude_model_usage_snapshots(inserts)
                    .await
                    .expect("concurrent insert")
            })
        })
        .collect::<Vec<_>>();
    let mut inserted = 0;
    for writer in writers {
        inserted += writer.await.expect("writer task");
    }

    let db = RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(&path)
        .await
        .expect("reader handle");
    let rows = stored_rows(&db).await;
    assert_eq!(inserted, 200);
    assert_eq!(rows.len(), 200);
    let distinct = rows
        .iter()
        .map(|(id, ..)| id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(distinct.len(), 200);
}

#[test]
fn claude_model_usage_resolution_by_dominance_and_finality() {
    let cases = [
        (
            vec![
                usage("msg_1", None, counters(10, 3)),
                usage("msg_1", Some("end_turn"), counters(10, 120)),
            ],
            authoritative(counters(10, 120)),
        ),
        (
            vec![
                usage("msg_1", None, counters(10, 3)),
                usage("msg_1", None, counters(10, 7)),
            ],
            authoritative(counters(10, 7)),
        ),
        (
            vec![
                usage("msg_1", None, counters(12, 3)),
                usage("msg_1", None, counters(10, 7)),
            ],
            UsageResolution::Conflicted,
        ),
        (
            vec![
                usage("msg_1", Some("end_turn"), with_cache(100, 20)),
                usage("msg_1", Some("end_turn"), counters(10, 50)),
            ],
            authoritative(with_cache(100, 20)),
        ),
        (
            vec![
                usage("msg_1", Some("end_turn"), with_cache(100, 20)),
                usage("msg_1", Some("end_turn"), counters(10, 60)),
            ],
            UsageResolution::Conflicted,
        ),
        (
            vec![
                usage("msg_1", None, counters(10, 90)),
                usage("msg_1", Some("end_turn"), counters(10, 50)),
            ],
            UsageResolution::Conflicted,
        ),
        (
            vec![
                usage("msg_1", Some("end_turn"), with_cache(200, 100)),
                usage("msg_1", Some("end_turn"), with_cache(100, 200)),
            ],
            UsageResolution::Conflicted,
        ),
        (
            vec![
                usage("msg_1", Some("end_turn"), with_cache(100, 100)),
                usage("msg_1", Some("end_turn"), with_cache(200, 100)),
                usage("msg_1", None, with_cache(50, 100)),
            ],
            authoritative(with_cache(200, 100)),
        ),
    ];

    for (snapshots, expected) in cases {
        assert_eq!(
            resolve_every_permutation(&snapshots),
            expected,
            "{snapshots:?}"
        );
    }
}

#[test]
fn claude_model_usage_identity_disagreement_among_candidates_is_conflicted() {
    let opus = usage("msg_1", Some("end_turn"), counters(10, 50));
    let cases = [
        (
            ClaudeModelUsageSnapshot {
                model_id: Some(String::from("claude/claude-sonnet-5-5")),
                ..opus.clone()
            },
            UsageResolution::Conflicted,
        ),
        (
            ClaudeModelUsageSnapshot {
                request_id: Some(String::from("req_other")),
                ..opus.clone()
            },
            UsageResolution::Conflicted,
        ),
        (
            ClaudeModelUsageSnapshot {
                stop_reason: Some(String::from("tool_use")),
                ..opus.clone()
            },
            UsageResolution::Conflicted,
        ),
        (
            ClaudeModelUsageSnapshot {
                request_id: None,
                model_id: None,
                ..opus.clone()
            },
            authoritative(counters(10, 50)),
        ),
    ];

    for (other, expected) in cases {
        assert_eq!(
            resolve_every_permutation(&[opus.clone(), other.clone()]),
            expected,
            "{other:?}"
        );
    }
}

#[test]
fn claude_model_usage_iterations_are_compared_by_position() {
    let iterations = |values: &[(u64, u64)]| {
        Some(
            values
                .iter()
                .map(|&(input, output)| counters(input, output))
                .collect::<Vec<_>>(),
        )
    };
    let with_iterations = |values: &[(u64, u64)]| ClaudeModelUsageSnapshot {
        iterations: iterations(values),
        ..usage("msg_1", Some("end_turn"), counters(10, 50))
    };
    let cases = [
        (
            [
                usage("msg_1", Some("end_turn"), counters(10, 50)),
                with_iterations(&[(4, 20), (10, 50)]),
            ],
            UsageResolution::Authoritative {
                counters: counters(10, 50),
                iterations: iterations(&[(4, 20), (10, 50)]),
            },
        ),
        (
            [
                with_iterations(&[(10, 50)]),
                with_iterations(&[(4, 20), (10, 50)]),
            ],
            UsageResolution::Conflicted,
        ),
        (
            [
                with_iterations(&[(4, 20), (10, 50)]),
                with_iterations(&[(10, 50), (4, 20)]),
            ],
            UsageResolution::Conflicted,
        ),
    ];

    for (snapshots, expected) in cases {
        assert_eq!(
            resolve_every_permutation(&snapshots),
            expected,
            "{snapshots:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_model_usage_resolved_totals_match_hand_computed_fixture() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;

    let streamed = usage("msg_streamed", Some("end_turn"), with_cache(1_000, 200));
    let progressive_partial = usage("msg_progressive", None, counters(5, 2));
    let progressive_final = usage("msg_progressive", Some("tool_use"), counters(5, 80));
    let interrupted = usage("msg_interrupted", None, counters(7, 3));
    let forked_parent = usage("msg_fork_parent", Some("tool_use"), counters(11, 30));
    let subagent_own = usage("msg_subagent", Some("end_turn"), counters(13, 40));

    let main = "cc_session-main";
    let main_transcript = vec![
        usage_insert(main, None, 10, &streamed),
        usage_insert(main, None, 10, &streamed),
        usage_insert(main, None, 10, &streamed),
        usage_insert(main, None, 10, &progressive_partial),
        usage_insert(main, None, 10, &progressive_final),
        usage_insert(main, None, 10, &interrupted),
        usage_insert(main, None, 10, &forked_parent),
    ];
    let subagent_transcript = vec![
        usage_insert(main, Some("agent-1"), 20, &forked_parent),
        usage_insert(main, Some("agent-1"), 20, &subagent_own),
    ];
    let copied_session = main_transcript
        .iter()
        .map(|input| usage_insert("cc_session-copy", None, 30, &input.snapshot))
        .collect::<Vec<_>>();

    for batch in [main_transcript, subagent_transcript, copied_session] {
        db.insert_claude_model_usage_snapshots(batch)
            .await
            .expect("insert fixture batch");
    }
    assert_eq!(stored_rows(&db).await.len(), 6);

    let resolved = resolve_authoritative_usage(&stored_usage_payloads(&db).await);
    assert_eq!(resolved.len(), 5);
    let mut totals = ClaudeModelUsageCounters::default();
    for resolution in resolved.values() {
        let UsageResolution::Authoritative { counters, .. } = resolution else {
            panic!("fixture invocation is conflicted: {resolution:?}");
        };
        for (total, value) in [
            (&mut totals.input_tokens, counters.input_tokens),
            (&mut totals.output_tokens, counters.output_tokens),
            (
                &mut totals.cache_read_input_tokens,
                counters.cache_read_input_tokens,
            ),
            (
                &mut totals.cache_creation_input_tokens,
                counters.cache_creation_input_tokens,
            ),
        ] {
            if let Some(value) = value {
                *total = Some(total.unwrap_or(0) + value);
            }
        }
    }

    assert_eq!(
        totals,
        ClaudeModelUsageCounters {
            input_tokens: Some(10 + 5 + 7 + 11 + 13),
            output_tokens: Some(50 + 80 + 3 + 30 + 40),
            cache_read_input_tokens: Some(1_000),
            cache_creation_input_tokens: Some(200),
            ..ClaudeModelUsageCounters::default()
        }
    );
}

use super::ClaudeModelInvocationTimeInsert;

fn invocation_time_insert(
    session_id: &str,
    agent_id: Option<&str>,
    observed_at_ms: i64,
    message_id: &str,
    invocation_at_ms: i64,
) -> ClaudeModelInvocationTimeInsert {
    ClaudeModelInvocationTimeInsert {
        session_id: session_id.to_string(),
        agent_id: agent_id.map(str::to_string),
        observed_at_ms,
        message_id: message_id.to_string(),
        invocation_at_ms,
    }
}

fn expected_invocation_time_id(payload: &str) -> String {
    expected_usage_id(payload).replacen("claude-usage-", "claude-invocation-time-", 1)
}

async fn earliest_invocation_times(db: &RepositoryAgentTraceDb) -> BTreeMap<String, i64> {
    let payloads = db
        .query_map("SELECT payload FROM agent_observations", (), |row| {
            let payload: String = row.get(0)?;
            Ok(serde_json::from_str::<AgentObservationPayload>(&payload)?)
        })
        .await
        .expect("agent_observations payloads");
    let mut earliest = BTreeMap::new();
    for payload in payloads {
        if let AgentObservationPayload::ClaudeModelInvocationTime {
            message_id,
            invocation_at_ms,
        } = payload
        {
            earliest
                .entry(message_id)
                .and_modify(|known: &mut i64| *known = (*known).min(invocation_at_ms))
                .or_insert(invocation_at_ms);
        }
    }
    earliest
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_model_invocation_time_is_content_addressed_and_append_only() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;

    let first = invocation_time_insert("cc_session-a", None, 10, "msg_a", 5_000);
    assert_eq!(
        db.insert_claude_model_invocation_times(vec![first.clone(), first.clone()])
            .await
            .expect("first insert"),
        1
    );
    let rows = stored_rows(&db).await;
    let expected_json =
        r#"{"type":"claude_model_invocation_time","message_id":"msg_a","invocation_at_ms":5000}"#;
    assert_eq!(
        rows,
        vec![(
            expected_invocation_time_id(expected_json),
            String::from("cc_session-a"),
            None,
            10,
            String::from(expected_json),
        )]
    );

    let copy = invocation_time_insert("cc_session-copy", Some("agent-fork"), 99, "msg_a", 5_000);
    assert_eq!(
        db.insert_claude_model_invocation_times(vec![first, copy])
            .await
            .expect("replay and copy"),
        0
    );
    assert_eq!(stored_rows(&db).await, rows);

    assert_eq!(
        db.insert_claude_model_invocation_times(vec![invocation_time_insert(
            "cc_session-a",
            None,
            20,
            "msg_a",
            4_000,
        )])
        .await
        .expect("earlier time"),
        1
    );
    let after = stored_rows(&db).await;
    assert_eq!(after.len(), 2);
    assert_eq!(&after[..1], &rows[..]);
    assert_eq!(
        earliest_invocation_times(&db).await,
        BTreeMap::from([(String::from("msg_a"), 4_000)])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_model_invocation_time_rejects_negative_time_and_writes_nothing() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;

    db.insert_claude_model_invocation_times(vec![
        invocation_time_insert("cc_session-a", None, 10, "msg_a", 5_000),
        invocation_time_insert("cc_session-a", None, 10, "msg_b", -1),
    ])
    .await
    .expect_err("negative invocation time must be rejected");

    assert!(stored_rows(&db).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_model_invocation_time_leaves_usage_snapshots_and_selection_unchanged() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;

    let partial = usage("msg_a", None, counters(5, 2));
    let final_snapshot = usage("msg_a", Some("end_turn"), counters(5, 80));
    db.insert_claude_model_usage_snapshots(vec![
        usage_insert("cc_session-a", None, 10, &partial),
        usage_insert("cc_session-a", None, 10, &final_snapshot),
    ])
    .await
    .expect("insert usage");
    let usage_rows = stored_rows(&db).await;
    let resolved = resolve_authoritative_usage(&stored_usage_payloads(&db).await);

    db.insert_claude_model_invocation_times(vec![
        invocation_time_insert("cc_session-a", None, 30, "msg_a", 9_000),
        invocation_time_insert("cc_session-a", None, 40, "msg_a", 1_000),
    ])
    .await
    .expect("insert invocation times");

    let rows = stored_rows(&db).await;
    assert_eq!(&rows[..usage_rows.len()], &usage_rows[..]);
    for (observation_id, _, _, _, payload) in &usage_rows {
        assert_eq!(observation_id, &expected_usage_id(payload));
    }
    assert_eq!(stored_usage_payloads(&db).await.len(), 2);
    assert_eq!(
        resolve_authoritative_usage(&stored_usage_payloads(&db).await),
        resolved
    );
    assert_eq!(
        earliest_invocation_times(&db).await,
        BTreeMap::from([(String::from("msg_a"), 1_000)])
    );
}

use std::collections::HashSet;

use super::{
    ClaudeRequestSource, ConsumptionKey, ExecutionObservationInsert, OpenCodeRequestSource,
    RequestKey, RequestOutcome, RequestUsage, TokenCounters, TurnKey, TurnOutcome,
};

const THREAD: &str = "01a27a12-49b7-7b02-907f-5969e746c4df";
const TURN: &str = "01a27a12-5305-74f1-8a28-4a1e51296e4e";
const REQUEST: &str = "9dcea7d9-f143-4dcd-ae13-a1a9446f3ed5";

fn request_key(attempt_number: u32) -> RequestKey {
    RequestKey::Codex {
        thread_id: THREAD.to_string(),
        request_id: REQUEST.to_string(),
        attempt_number,
    }
}

fn turn_key() -> TurnKey {
    TurnKey::Codex {
        thread_id: THREAD.to_string(),
        turn_id: TURN.to_string(),
    }
}

fn execution_insert(
    observed_at_ms: i64,
    payload: AgentObservationPayload,
) -> ExecutionObservationInsert {
    ExecutionObservationInsert {
        session_id: format!("cx_{THREAD}"),
        agent_id: None,
        observed_at_ms,
        payload,
    }
}

fn request_ended(response_id: Option<&str>, usage: RequestUsage) -> AgentObservationPayload {
    AgentObservationPayload::RequestEnded {
        request: request_key(1),
        kind: String::from("sampling"),
        model_id: None,
        outcome: RequestOutcome::Completed,
        response_id: response_id.map(str::to_string),
        api_request_id: None,
        provider_request_id: None,
        started_at_ms: None,
        error: None,
        usage,
    }
}

async fn execution_rows(db: &RepositoryAgentTraceDb) -> Vec<(String, String, i64, String)> {
    db.query_map(
        "SELECT observation_id, harness, observed_at_ms, payload FROM agent_observations ORDER BY id ASC",
        (),
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )
    .await
    .expect("agent_observations rows")
}

#[tokio::test(flavor = "multi_thread")]
async fn execution_observations_are_content_addressed_and_replay_without_new_rows() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;
    let link = AgentObservationPayload::RequestTurnLinked {
        request: request_key(1),
        turn: turn_key(),
    };
    let payloads = [
        AgentObservationPayload::TurnStarted { turn: turn_key() },
        AgentObservationPayload::TurnEnded {
            turn: turn_key(),
            outcome: TurnOutcome::Interrupted,
        },
        AgentObservationPayload::RequestStarted {
            request: request_key(2),
            kind: String::from("foreground_compaction"),
            model_id: None,
        },
        request_ended(
            Some("resp_1"),
            RequestUsage::Provisional(TokenCounters {
                output_tokens: Some(5),
                ..TokenCounters::default()
            }),
        ),
        link.clone(),
        link,
    ];
    let inserts = |observed_at_ms| {
        payloads
            .iter()
            .map(|payload| execution_insert(observed_at_ms, payload.clone()))
            .collect::<Vec<_>>()
    };

    let inserted = db
        .insert_execution_observations(inserts(10))
        .await
        .expect("first insert");
    let replayed = db
        .insert_execution_observations(inserts(99))
        .await
        .expect("replayed insert");

    assert_eq!((inserted, replayed), (5, 0));
    let rows = execution_rows(&db).await;
    for ((observation_id, harness, observed_at_ms, stored), payload) in rows.iter().zip(&payloads) {
        assert_eq!(
            observation_id,
            &expected_usage_id(stored).replacen("claude-usage-", "exec-", 1)
        );
        assert_eq!((harness.as_str(), *observed_at_ms), ("codex", 10));
        assert_eq!(
            &serde_json::from_str::<AgentObservationPayload>(stored).expect("payload"),
            payload
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn execution_observation_enrichment_keeps_the_request_key_and_changes_the_observation_id() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;
    let started = |model_id: Option<&str>| AgentObservationPayload::RequestStarted {
        request: request_key(1),
        kind: String::from("sampling"),
        model_id: model_id.map(str::to_string),
    };

    db.insert_execution_observations(
        [
            started(None),
            started(Some("gpt-6-luna")),
            request_ended(None, RequestUsage::Unreported),
            request_ended(Some("resp_1"), RequestUsage::Unreported),
        ]
        .into_iter()
        .map(|payload| execution_insert(1, payload))
        .collect(),
    )
    .await
    .expect("insert");

    let rows = execution_rows(&db).await;
    let ids: HashSet<&str> = rows.iter().map(|(id, ..)| id.as_str()).collect();
    let keys: HashSet<RequestKey> = rows
        .iter()
        .map(
            |(.., stored)| match serde_json::from_str(stored).expect("payload") {
                AgentObservationPayload::RequestStarted { request, .. }
                | AgentObservationPayload::RequestEnded { request, .. } => request,
                other => panic!("unexpected payload {other:?}"),
            },
        )
        .collect();
    assert_eq!(ids.len(), 4);
    assert_eq!(keys, HashSet::from([request_key(1)]));
}

#[tokio::test(flavor = "multi_thread")]
async fn execution_insert_rejects_missing_required_identifiers_but_not_optional_metadata() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;
    let valid = execution_insert(1, AgentObservationPayload::TurnStarted { turn: turn_key() });
    let rejected = [
        AgentObservationPayload::TurnStarted {
            turn: TurnKey::Codex {
                thread_id: THREAD.to_string(),
                turn_id: String::new(),
            },
        },
        AgentObservationPayload::RequestStarted {
            request: request_key(1),
            kind: String::new(),
            model_id: None,
        },
        AgentObservationPayload::ClaudeSessionEnd {
            reason: String::from("exit"),
            prompt_id: None,
        },
    ];

    for payload in rejected {
        let result = db
            .insert_execution_observations(vec![valid.clone(), execution_insert(1, payload)])
            .await;
        assert!(result.is_err());
    }
    assert!(execution_rows(&db).await.is_empty());

    let inserted = db
        .insert_execution_observations(vec![execution_insert(
            1,
            request_ended(Some(""), RequestUsage::Unreported),
        )])
        .await
        .expect("empty optional response ID is accepted");
    assert_eq!(inserted, 1);
}

const CLAUDE_PROMPT: &str = "c9c65e63-6ce6-49a2-858d-24bb1b5ad121";
const CLAUDE_MESSAGE: &str = "msg_011Ci3dm1MnmPf8N1wAkZera";

fn claude_request(source: ClaudeRequestSource, native_id: &str) -> RequestKey {
    RequestKey::Claude {
        source,
        native_id: native_id.to_string(),
    }
}

fn claude_turn(prompt_id: &str) -> TurnKey {
    TurnKey::Claude {
        prompt_id: prompt_id.to_string(),
    }
}

fn claude_execution_insert(payload: AgentObservationPayload) -> ExecutionObservationInsert {
    ExecutionObservationInsert {
        session_id: String::from("cc_bf9cb259-174f-4970-ba24-7880ff7a0ad2"),
        agent_id: None,
        observed_at_ms: 10,
        payload,
    }
}

#[test]
fn claude_execution_keys_serialize_with_the_claude_harness_tag_and_native_ids() {
    let ended = AgentObservationPayload::RequestEnded {
        request: claude_request(ClaudeRequestSource::ApiMessage, CLAUDE_MESSAGE),
        kind: String::from("assistant_message"),
        model_id: Some(String::from("claude/claude-haiku-5-5")),
        outcome: RequestOutcome::Completed,
        response_id: None,
        api_request_id: Some(String::from("b71dae9d-471b-49d9-aa5c-d1d5c6d2fdc8")),
        provider_request_id: Some(String::from("req_011Ci3dm1G5fn6HRgxUHQwRC")),
        started_at_ms: Some(1_797_343_321_992),
        error: None,
        usage: RequestUsage::Final(TokenCounters {
            input_tokens: Some(2),
            ..TokenCounters::default()
        }),
    };
    let link = AgentObservationPayload::RequestTurnLinked {
        request: claude_request(
            ClaudeRequestSource::ModelCall,
            "req_011Ci3dt4obkYBF1mfw6ZcHd",
        ),
        turn: claude_turn(CLAUDE_PROMPT),
    };

    assert_eq!(
        serde_json::to_string(&ended).expect("serialize"),
        concat!(
            r#"{"type":"request_ended","request":{"harness":"claude","source":"api_message","native_id":"msg_011Ci3dm1MnmPf8N1wAkZera"},"#,
            r#""kind":"assistant_message","model_id":"claude/claude-haiku-5-5","outcome":"completed","#,
            r#""api_request_id":"b71dae9d-471b-49d9-aa5c-d1d5c6d2fdc8","provider_request_id":"req_011Ci3dm1G5fn6HRgxUHQwRC","#,
            r#""started_at_ms":1797343321992,"usage":{"state":"final","input_tokens":2}}"#
        )
    );
    assert_eq!(
        serde_json::to_string(&link).expect("serialize"),
        concat!(
            r#"{"type":"request_turn_linked","request":{"harness":"claude","source":"model_call","native_id":"req_011Ci3dt4obkYBF1mfw6ZcHd"},"#,
            r#""turn":{"harness":"claude","prompt_id":"c9c65e63-6ce6-49a2-858d-24bb1b5ad121"}}"#
        )
    );
    for payload in [ended, link] {
        let stored = serde_json::to_string(&payload).expect("serialize");
        assert_eq!(
            serde_json::from_str::<AgentObservationPayload>(&stored).expect("deserialize"),
            payload
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_execution_observations_store_claude_harness_rows_and_reject_empty_native_ids() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;
    let turn_started = AgentObservationPayload::TurnStarted {
        turn: claude_turn(CLAUDE_PROMPT),
    };
    let link = AgentObservationPayload::RequestTurnLinked {
        request: claude_request(ClaudeRequestSource::ApiMessage, CLAUDE_MESSAGE),
        turn: claude_turn(CLAUDE_PROMPT),
    };

    for rejected in [
        AgentObservationPayload::TurnEnded {
            turn: claude_turn(""),
            outcome: TurnOutcome::Completed,
        },
        AgentObservationPayload::RequestTurnLinked {
            request: claude_request(ClaudeRequestSource::ModelCall, ""),
            turn: claude_turn(CLAUDE_PROMPT),
        },
    ] {
        let result = db
            .insert_execution_observations(vec![
                claude_execution_insert(turn_started.clone()),
                claude_execution_insert(rejected),
            ])
            .await;
        assert!(result.is_err());
    }
    assert!(execution_rows(&db).await.is_empty());

    let inserts = || {
        vec![
            claude_execution_insert(turn_started.clone()),
            claude_execution_insert(link.clone()),
            claude_execution_insert(link.clone()),
        ]
    };
    let inserted = db
        .insert_execution_observations(inserts())
        .await
        .expect("insert");
    let replayed = db
        .insert_execution_observations(inserts())
        .await
        .expect("replay");

    assert_eq!((inserted, replayed), (2, 0));
    for (observation_id, harness, _, stored) in execution_rows(&db).await {
        assert_eq!(harness, "claude");
        assert_eq!(
            observation_id,
            expected_usage_id(&stored).replacen("claude-usage-", "exec-", 1)
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pi_execution_observations_store_pi_harness_rows_and_reject_empty_native_ids() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;
    let pi_key = |session_id: &str, entry_id: &str| (session_id.to_owned(), entry_id.to_owned());
    let turn = |(session_id, entry_id): (String, String)| TurnKey::Pi {
        session_id,
        entry_id,
    };
    let consumption = |(session_id, entry_id): (String, String), kind: &str| {
        AgentObservationPayload::SessionConsumptionObserved {
            consumption: ConsumptionKey::Pi {
                session_id,
                entry_id,
            },
            kind: kind.to_owned(),
            model_id: None,
            trigger: None,
            usage: RequestUsage::Unreported,
        }
    };
    let input = |turn_key, entry_id: &str| AgentObservationPayload::InputObserved {
        turn: turn(turn_key),
        entry_id: entry_id.to_owned(),
        delivery: None,
    };
    let pi_insert = |payload| ExecutionObservationInsert {
        session_id: String::from("pi_01a27a07-a668-74c2-8b1c-75757ab62ccd"),
        agent_id: None,
        observed_at_ms: 10,
        payload,
    };
    let valid_input = input(pi_key("s", "e222544b"), "8424db2b");
    let valid_consumption = consumption(pi_key("s", "ec9240af"), "compaction");

    for rejected in [
        input(pi_key("s", "e222544b"), ""),
        input(pi_key("", "e222544b"), "8424db2b"),
        consumption(pi_key("s", ""), "compaction"),
        consumption(pi_key("s", "ec9240af"), ""),
        AgentObservationPayload::RequestTurnLinked {
            request: RequestKey::Pi {
                session_id: String::from("s"),
                entry_id: String::new(),
            },
            turn: turn(pi_key("s", "e222544b")),
        },
    ] {
        let result = db
            .insert_execution_observations(vec![
                pi_insert(valid_input.clone()),
                pi_insert(rejected),
            ])
            .await;
        assert!(result.is_err());
    }
    assert!(execution_rows(&db).await.is_empty());

    let inserted = db
        .insert_execution_observations(vec![pi_insert(valid_input), pi_insert(valid_consumption)])
        .await
        .expect("insert");

    assert_eq!(inserted, 2);
    let harnesses: Vec<String> = execution_rows(&db)
        .await
        .into_iter()
        .map(|(_, harness, _, _)| harness)
        .collect();
    assert_eq!(harnesses, ["pi", "pi"]);
}

const OPENCODE_SESSION: &str = "ses_1f2e3d4c5b6aFfEeDdCcBbAa09";
const OPENCODE_USER_MESSAGE: &str = "msg_1f2e3d4c6001AbCdEfGhIjKl01";
const OPENCODE_STEP_MESSAGE: &str = "msg_1f2e3d4c7002MnOpQrStUvWx02";

fn opencode_request(
    session_id: &str,
    source: OpenCodeRequestSource,
    native_id: &str,
) -> RequestKey {
    RequestKey::OpenCode {
        session_id: session_id.to_string(),
        source,
        native_id: native_id.to_string(),
    }
}

fn opencode_turn(session_id: &str, first_user_message_id: &str) -> TurnKey {
    TurnKey::OpenCode {
        session_id: session_id.to_string(),
        first_user_message_id: first_user_message_id.to_string(),
    }
}

fn opencode_step_ended(request: RequestKey, started_at_ms: Option<i64>) -> AgentObservationPayload {
    AgentObservationPayload::RequestEnded {
        request,
        kind: String::from("step"),
        model_id: Some(String::from("opencode/big-pickle")),
        outcome: RequestOutcome::Completed,
        response_id: None,
        api_request_id: None,
        provider_request_id: None,
        started_at_ms,
        error: None,
        usage: RequestUsage::Final(TokenCounters {
            input_tokens: Some(5017),
            reasoning_tokens: Some(0),
            ..TokenCounters::default()
        }),
    }
}

fn opencode_execution_insert(payload: AgentObservationPayload) -> ExecutionObservationInsert {
    ExecutionObservationInsert {
        session_id: format!("oc_{OPENCODE_SESSION}"),
        agent_id: None,
        observed_at_ms: 10,
        payload,
    }
}

#[test]
fn opencode_execution_keys_serialize_with_the_opencode_harness_tag_and_native_ids() {
    let step = opencode_request(
        OPENCODE_SESSION,
        OpenCodeRequestSource::AssistantMessage,
        OPENCODE_STEP_MESSAGE,
    );
    let ended = opencode_step_ended(step.clone(), Some(1_797_343_321_992));
    let without_start = opencode_step_ended(step, None);
    let link = AgentObservationPayload::RequestTurnLinked {
        request: opencode_request(
            OPENCODE_SESSION,
            OpenCodeRequestSource::CompactionInput,
            OPENCODE_USER_MESSAGE,
        ),
        turn: opencode_turn(OPENCODE_SESSION, OPENCODE_USER_MESSAGE),
    };

    assert_eq!(
        serde_json::to_string(&ended).expect("serialize"),
        concat!(
            r#"{"type":"request_ended","request":{"harness":"opencode","session_id":"ses_1f2e3d4c5b6aFfEeDdCcBbAa09","#,
            r#""source":"assistant_message","native_id":"msg_1f2e3d4c7002MnOpQrStUvWx02"},"#,
            r#""kind":"step","model_id":"opencode/big-pickle","outcome":"completed","#,
            r#""started_at_ms":1797343321992,"usage":{"state":"final","input_tokens":5017,"reasoning_tokens":0}}"#
        )
    );
    assert!(!serde_json::to_string(&without_start)
        .expect("serialize")
        .contains("started_at_ms"));
    assert_eq!(
        serde_json::to_string(&link).expect("serialize"),
        concat!(
            r#"{"type":"request_turn_linked","request":{"harness":"opencode","session_id":"ses_1f2e3d4c5b6aFfEeDdCcBbAa09","#,
            r#""source":"compaction_input","native_id":"msg_1f2e3d4c6001AbCdEfGhIjKl01"},"#,
            r#""turn":{"harness":"opencode","session_id":"ses_1f2e3d4c5b6aFfEeDdCcBbAa09","#,
            r#""first_user_message_id":"msg_1f2e3d4c6001AbCdEfGhIjKl01"}}"#
        )
    );
    for payload in [ended, without_start, link] {
        let stored = serde_json::to_string(&payload).expect("serialize");
        assert_eq!(
            serde_json::from_str::<AgentObservationPayload>(&stored).expect("deserialize"),
            payload
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn opencode_request_keys_with_equal_native_ids_and_different_sources_are_distinct() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;
    let step = opencode_request(
        OPENCODE_SESSION,
        OpenCodeRequestSource::AssistantMessage,
        OPENCODE_STEP_MESSAGE,
    );
    let compaction = opencode_request(
        OPENCODE_SESSION,
        OpenCodeRequestSource::CompactionInput,
        OPENCODE_STEP_MESSAGE,
    );
    assert_ne!(step, compaction);

    let started = |request: RequestKey| {
        opencode_execution_insert(AgentObservationPayload::RequestStarted {
            request,
            kind: String::from("step"),
            model_id: None,
        })
    };
    let inserted = db
        .insert_execution_observations(vec![started(step), started(compaction)])
        .await
        .expect("insert");

    assert_eq!(inserted, 2);
    let ids: HashSet<String> = execution_rows(&db)
        .await
        .into_iter()
        .map(|(observation_id, ..)| observation_id)
        .collect();
    assert_eq!(ids.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn opencode_execution_observations_store_opencode_harness_rows_and_reject_empty_native_ids() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;
    let turn_started = AgentObservationPayload::TurnStarted {
        turn: opencode_turn(OPENCODE_SESSION, OPENCODE_USER_MESSAGE),
    };
    let step = opencode_request(
        OPENCODE_SESSION,
        OpenCodeRequestSource::AssistantMessage,
        OPENCODE_STEP_MESSAGE,
    );
    let link = AgentObservationPayload::RequestTurnLinked {
        request: step.clone(),
        turn: opencode_turn(OPENCODE_SESSION, OPENCODE_USER_MESSAGE),
    };
    let ended = opencode_step_ended(step, Some(1_797_343_321_992));

    for rejected in [
        AgentObservationPayload::TurnEnded {
            turn: opencode_turn("", OPENCODE_USER_MESSAGE),
            outcome: TurnOutcome::Completed,
        },
        AgentObservationPayload::TurnEnded {
            turn: opencode_turn(OPENCODE_SESSION, ""),
            outcome: TurnOutcome::Interrupted,
        },
        AgentObservationPayload::RequestTurnLinked {
            request: opencode_request(
                "",
                OpenCodeRequestSource::AssistantMessage,
                OPENCODE_STEP_MESSAGE,
            ),
            turn: opencode_turn(OPENCODE_SESSION, OPENCODE_USER_MESSAGE),
        },
        opencode_step_ended(
            opencode_request(OPENCODE_SESSION, OpenCodeRequestSource::CompactionInput, ""),
            None,
        ),
    ] {
        let result = db
            .insert_execution_observations(vec![
                opencode_execution_insert(turn_started.clone()),
                opencode_execution_insert(rejected),
            ])
            .await;
        assert!(result.is_err());
    }
    assert!(execution_rows(&db).await.is_empty());

    let inserts = || {
        vec![
            opencode_execution_insert(turn_started.clone()),
            opencode_execution_insert(link.clone()),
            opencode_execution_insert(ended.clone()),
            opencode_execution_insert(link.clone()),
        ]
    };
    let inserted = db
        .insert_execution_observations(inserts())
        .await
        .expect("insert");
    let replayed = db
        .insert_execution_observations(inserts())
        .await
        .expect("replay");

    assert_eq!((inserted, replayed), (3, 0));
    let rows = execution_rows(&db).await;
    assert_eq!(rows.len(), 3);
    for (observation_id, harness, _, stored) in rows {
        assert_eq!(harness, "opencode");
        assert_eq!(
            observation_id,
            expected_usage_id(&stored).replacen("claude-usage-", "exec-", 1)
        );
    }
}

#[test]
fn claude_subagent_lifecycle_turn_has_no_thread_to_match_the_agent_id() {
    let observation = AgentObservation {
        session_id: String::from("cc_session-a"),
        agent_id: Some(String::from("a2064ec8d17ac8933")),
        harness: "claude",
        observed_at_ms: 10,
        payload: AgentObservationPayload::SubagentStarted {
            agent_type: None,
            turn: Some(claude_turn(CLAUDE_PROMPT)),
        },
    };

    assert_eq!(
        observation
            .payload
            .validate_subagent_identity(observation.agent_id.as_deref()),
        Ok(())
    );
}

use super::SubagentIdentityError;
use serde_json::json;

const CHILD_THREAD: &str = "01a27a12-6000-7000-8000-00000000c41d";
const CHILD_TURN: &str = "01a27a12-6000-7000-8000-0000000071e2";

fn child_turn() -> serde_json::Value {
    json!({"harness": "codex", "thread_id": CHILD_THREAD, "turn_id": CHILD_TURN})
}

fn shared_payload(value: serde_json::Value) -> AgentObservationPayload {
    serde_json::from_value(value).expect("shared lifecycle payload")
}

fn shared_observation(agent_id: Option<&str>, payload: serde_json::Value) -> AgentObservation {
    AgentObservation {
        session_id: format!("cx_{THREAD}"),
        agent_id: agent_id.map(str::to_string),
        harness: "codex",
        observed_at_ms: 10,
        payload: shared_payload(payload),
    }
}

#[test]
fn shared_lifecycle_variants_round_trip_with_snake_case_type() {
    let turn = child_turn();
    let populated = [
        json!({"type": "session_started", "source": "resume", "model_id": "gpt-6-luna"}),
        json!({"type": "session_ended", "reason": "logout"}),
        json!({"type": "model_changed", "from_model": "a", "to_model": "b", "source": "user"}),
        json!({"type": "subagent_started", "agent_type": "explorer", "turn": turn}),
        json!({"type": "subagent_ended", "agent_type": "explorer", "turn": turn}),
        json!({"type": "compaction_started", "trigger": "auto", "turn": turn}),
        json!({"type": "compaction_ended", "trigger": "manual", "turn": turn}),
        json!({"type": "permission_requested", "tool_name": "Bash", "tool_call_id": "call_1", "permission_mode": "default"}),
        json!({"type": "permission_denied", "tool_name": "Bash", "tool_call_id": "call_1", "reason": "blocked by policy", "permission_mode": "auto"}),
        json!({"type": "working_directory_changed", "old_cwd": "/a", "new_cwd": "/b"}),
    ];
    let minimal = [
        json!({"type": "session_started"}),
        json!({"type": "session_ended"}),
        json!({"type": "model_changed"}),
        json!({"type": "subagent_started"}),
        json!({"type": "subagent_ended"}),
        json!({"type": "compaction_started"}),
        json!({"type": "compaction_ended"}),
        json!({"type": "permission_requested", "tool_name": "Bash"}),
        json!({"type": "permission_denied", "tool_name": "Bash"}),
        json!({"type": "working_directory_changed"}),
    ];

    for (populated, minimal) in populated.iter().zip(&minimal) {
        assert_eq!(populated["type"], minimal["type"]);
        for stored in [populated, minimal] {
            let payload = shared_payload(stored.clone());
            let serialized = serde_json::to_value(&payload).expect("serialize");
            assert_eq!(&serialized, stored);
            assert_eq!(shared_payload(serialized), payload, "{stored}");
        }
    }
    for type_name in ["permission_requested", "permission_denied"] {
        let result = serde_json::from_value::<AgentObservationPayload>(json!({"type": type_name}));
        assert!(result.is_err(), "{type_name}");
    }
}

fn is_uuid_v7(observation_id: &str) -> bool {
    uuid::Uuid::parse_str(observation_id).is_ok_and(|id| id.get_version_num() == 7)
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_lifecycle_subagent_facts_with_turn_are_content_addressed() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;
    let facts = [
        json!({"type": "subagent_started", "agent_type": "explorer", "turn": child_turn()}),
        json!({"type": "subagent_ended", "agent_type": "explorer", "turn": child_turn()}),
    ];

    let mut inserted = Vec::new();
    for _ in 0..2 {
        for fact in &facts {
            inserted.push(
                db.insert_agent_observation(shared_observation(Some(CHILD_THREAD), fact.clone()))
                    .await
                    .expect("insert"),
            );
        }
    }

    assert_eq!(inserted, [1, 1, 0, 0]);
    let rows = stored_rows(&db).await;
    assert_eq!(rows.len(), 2);
    for (observation_id, _, agent_id, _, payload) in &rows {
        assert_eq!(
            observation_id,
            &expected_usage_id(payload).replacen("claude-usage-", "life-", 1)
        );
        assert_eq!(agent_id.as_deref(), Some(CHILD_THREAD));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_lifecycle_observations_without_native_identity_get_uuid_v7_per_delivery() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;
    let observations = [
        (
            None,
            json!({"type": "session_started", "source": "startup"}),
        ),
        (Some(CHILD_THREAD), json!({"type": "subagent_started"})),
        (
            None,
            json!({"type": "compaction_started", "trigger": "auto", "turn": child_turn()}),
        ),
        (
            None,
            json!({"type": "permission_denied", "tool_name": "Bash", "reason": "no"}),
        ),
        (
            None,
            json!({"type": "session_usage_reported", "tokens": {"input_tokens": 92}}),
        ),
    ];

    for _ in 0..2 {
        for (agent_id, payload) in &observations {
            let inserted = db
                .insert_agent_observation(shared_observation(*agent_id, payload.clone()))
                .await
                .expect("insert");
            assert_eq!(inserted, 1);
        }
    }

    let rows = stored_rows(&db).await;
    assert_eq!(rows.len(), observations.len() * 2);
    let ids: HashSet<&str> = rows.iter().map(|(id, ..)| id.as_str()).collect();
    assert_eq!(ids.len(), rows.len());
    assert!(ids.iter().all(|id| is_uuid_v7(id)), "{ids:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_lifecycle_subagent_fact_without_valid_native_identity_is_rejected_before_write() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = usage_db(&dir).await;
    let started =
        json!({"type": "subagent_started", "agent_type": "explorer", "turn": child_turn()});
    let ended = json!({"type": "subagent_ended", "turn": child_turn()});
    let missing = SubagentIdentityError::MissingAgentId;
    let mismatch = SubagentIdentityError::TurnThreadMismatch {
        agent_id: String::from("other-agent"),
        thread_id: CHILD_THREAD.to_string(),
    };
    let cases = [
        (None, &started, &missing),
        (
            Some(""),
            &json!({"type": "subagent_started", "agent_type": "explorer"}),
            &missing,
        ),
        (Some("  \t"), &ended, &missing),
        (None, &json!({"type": "subagent_ended"}), &missing),
        (Some("other-agent"), &started, &mismatch),
        (Some("other-agent"), &ended, &mismatch),
    ];

    for (agent_id, payload, expected) in cases {
        let error = db
            .insert_agent_observation(shared_observation(agent_id, payload.clone()))
            .await
            .expect_err("subagent fact should be rejected");
        assert_eq!(
            error.downcast_ref::<SubagentIdentityError>(),
            Some(expected),
            "{agent_id:?}"
        );
    }
    assert!(stored_rows(&db).await.is_empty());

    db.insert_agent_observation(shared_observation(
        None,
        json!({"type": "compaction_ended", "turn": child_turn()}),
    ))
    .await
    .expect("non-subagent turn needs no agent identity");
}

#[test]
fn session_usage_reported_round_trips_with_absent_counters_omitted_and_zero_kept() {
    let cases = [
        json!({"type": "session_usage_reported", "tokens": {"input_tokens": 92, "output_tokens": 7, "cache_read_tokens": 384, "cache_write_tokens": 0, "reasoning_tokens": 0}}),
        json!({"type": "session_usage_reported", "tokens": {"input_tokens": 4365, "total_tokens": 5680}}),
        json!({"type": "session_usage_reported", "tokens": {}}),
    ];
    for stored in cases {
        let payload = shared_payload(stored.clone());
        let serialized = serde_json::to_value(&payload).expect("serialize");
        assert_eq!(serialized, stored);
        assert_eq!(shared_payload(serialized), payload, "{stored}");
    }

    for invalid in [
        json!({"type": "session_usage_reported"}),
        json!({"type": "session_usage_reported", "tokens": {"input_tokens": -1}}),
    ] {
        let result = serde_json::from_value::<AgentObservationPayload>(invalid.clone());
        assert!(result.is_err(), "{invalid}");
    }
}
