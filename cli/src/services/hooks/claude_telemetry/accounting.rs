#![allow(
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::fs;
use std::time::Duration;

use super::observe::HookEvent;
use super::observe::ObserveError;
use super::state::{StateError, StateStore};
use super::test_support::*;

const MODEL: &str = "claude-opus-4-5";

fn prompt(h: &Harness, second: u64, id: &str) {
    h.append_main(&user_line(second, id, "hello"));
}

fn totals(
    observation: &super::observe::Observation,
) -> std::collections::BTreeMap<(String, String), f64> {
    token_totals(observation.metrics.as_ref().expect("metrics"))
}

fn input_total(observation: &super::observe::Observation) -> f64 {
    totals(observation)[&(MODEL.to_string(), "input".to_string())]
}

#[test]
fn history_before_the_baseline_is_never_counted() {
    let h = Harness::new();
    h.append_main(&user_line(1, "old", "earlier"));
    h.append_main(&simple_call(2, "req_old", MODEL, (900, 90, 0, 0)));

    assert!(h.observe(&HookEvent::UserPromptSubmit, 10).is_empty());
    prompt(&h, 11, "p1");
    h.append_main(&simple_call(12, "req_new", MODEL, (7, 3, 0, 0)));

    let observation = h.observe(&HookEvent::Stop, 13);
    assert_eq!(input_total(&observation), 7.0);
}

#[test]
fn events_without_state_create_nothing() {
    let h = Harness::new();
    h.append_main(&simple_call(2, "req_1", MODEL, (5, 5, 0, 0)));
    for event in [
        HookEvent::Stop,
        HookEvent::SessionEnd,
        HookEvent::StopFailure,
    ] {
        assert!(h.observe(&event, 20).is_empty());
    }
    assert!(!h.state_dir().exists());
}

#[test]
fn duplicate_stop_emits_no_points_and_no_second_turn_span() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));

    let first = h.observe(&HookEvent::Stop, 13);
    assert!(first.metrics.is_some());
    assert_eq!(
        spans_named(first.traces.as_ref().expect("traces"), "claude_code.turn").len(),
        1
    );

    assert!(h.observe(&HookEvent::Stop, 14).is_empty());
    assert!(h.observe(&HookEvent::StopFailure, 15).is_empty());
}

#[test]
fn repeated_session_end_accounts_once_deletes_state_and_never_baselines() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));

    let first = h.observe(&HookEvent::SessionEnd, 13);
    assert_eq!(input_total(&first), 7.0);
    assert!(!h.state_dir().exists());

    assert!(h.observe(&HookEvent::SessionEnd, 14).is_empty());
    assert!(!h.state_dir().exists());
}

#[test]
fn interrupted_turn_is_closed_by_the_next_prompt_before_opening_a_new_one() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    prompt(&h, 11, "p1");
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));

    let closed = h.observe(&HookEvent::UserPromptSubmit, 40);
    assert_eq!(input_total(&closed), 7.0);
    let turn = &spans_named(closed.traces.as_ref().expect("traces"), "claude_code.turn")[0];
    assert_eq!(
        turn.end_time_unix_nano,
        ns(12),
        "interrupted turn ends at its last record"
    );

    prompt(&h, 41, "p2");
    h.append_main(&simple_call(42, "req_2", MODEL, (11, 1, 0, 0)));
    let next = h.observe(&HookEvent::Stop, 43);
    assert_eq!(input_total(&next), 11.0);
    assert_eq!(
        next.metrics.as_ref().map(|m| points(m)[0].start_ns),
        Some(ns(12))
    );
}

#[test]
fn state_loss_rebaselines_at_the_next_prompt_without_recovering_history() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));
    fs::remove_dir_all(h.state_dir()).expect("lose state");

    h.append_main(&simple_call(13, "req_lost", MODEL, (100, 1, 0, 0)));
    assert!(h.observe(&HookEvent::Stop, 14).is_empty());

    h.observe(&HookEvent::UserPromptSubmit, 20);
    h.append_main(&simple_call(21, "req_2", MODEL, (5, 1, 0, 0)));
    assert_eq!(input_total(&h.observe(&HookEvent::Stop, 22)), 5.0);
}

#[test]
fn expired_state_rebaselines_at_the_prompt() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));

    let eight_days = 8 * 24 * 3600;
    assert!(h
        .observe(&HookEvent::UserPromptSubmit, 10 + eight_days)
        .is_empty());
    h.append_main(&simple_call(13, "req_2", MODEL, (5, 1, 0, 0)));
    assert_eq!(
        input_total(&h.observe(&HookEvent::Stop, 14 + eight_days)),
        5.0
    );
}

#[test]
fn fingerprint_change_deletes_state_and_exports_nothing_until_the_next_baseline() {
    let mut h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));

    h.fingerprint = "fingerprint-b".to_string();
    assert!(h.observe(&HookEvent::Stop, 13).is_empty());
    assert!(!h.state_dir().exists());

    h.fingerprint = FINGERPRINT.to_string();
    h.append_main(&simple_call(14, "req_2", MODEL, (50, 1, 0, 0)));
    assert!(h.observe(&HookEvent::Stop, 15).is_empty());

    h.observe(&HookEvent::UserPromptSubmit, 20);
    h.append_main(&simple_call(21, "req_3", MODEL, (3, 1, 0, 0)));
    assert_eq!(input_total(&h.observe(&HookEvent::Stop, 22)), 3.0);
}

#[test]
fn fingerprint_change_seen_at_a_prompt_baselines_immediately() {
    let mut h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));

    h.fingerprint = "fingerprint-b".to_string();
    assert!(h.observe(&HookEvent::UserPromptSubmit, 20).is_empty());
    h.append_main(&simple_call(21, "req_2", MODEL, (4, 1, 0, 0)));
    assert_eq!(input_total(&h.observe(&HookEvent::Stop, 22)), 4.0);
}

#[test]
fn corrupted_or_oversized_state_is_deleted_and_exports_nothing() {
    for garbage in [b"{not json".to_vec(), vec![b' '; 1024 * 1024 + 8]] {
        let h = Harness::new();
        h.observe(&HookEvent::UserPromptSubmit, 10);
        h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));
        fs::write(h.state_dir().join("state.json"), garbage).expect("corrupt");

        assert!(h.observe(&HookEvent::Stop, 13).is_empty());
        assert!(!h.state_dir().exists(), "corrupt state is removed");

        h.observe(&HookEvent::UserPromptSubmit, 20);
        h.append_main(&simple_call(21, "req_2", MODEL, (5, 1, 0, 0)));
        assert_eq!(input_total(&h.observe(&HookEvent::Stop, 22)), 5.0);
    }
}

#[test]
fn a_replaced_shorter_transcript_discards_state() {
    let h = Harness::new();
    h.append_main(&user_line(1, "p0", "earlier"));
    h.observe(&HookEvent::UserPromptSubmit, 10);
    fs::write(&h.transcript, "").expect("truncate");
    assert!(h.observe(&HookEvent::Stop, 11).is_empty());
    assert!(!h.state_dir().exists());
}

#[test]
fn lock_timeout_skips_the_event_and_leaves_state_untouched() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));

    let fast =
        StateStore::new(&h.dir.path().join("state")).with_lock_timeout(Duration::from_millis(40));
    let held = fast
        .open_session(SESSION, false)
        .expect("lock")
        .expect("session");
    let blocked = Harness {
        dir: tempfile::tempdir().expect("unused"),
        store: fast.clone(),
        transcript: h.transcript.clone(),
        fingerprint: h.fingerprint.clone(),
    };
    let result = blocked.try_observe(&HookEvent::Stop, 13);
    assert!(matches!(
        result,
        Err(ObserveError::State(StateError::LockTimedOut { .. }))
    ));
    drop(held);

    assert_eq!(input_total(&h.observe(&HookEvent::Stop, 14)), 7.0);
}

#[test]
fn partial_trailing_record_is_not_consumed_and_counted_keys_are_not_recounted() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    prompt(&h, 11, "p1");
    let first = simple_call(12, "req_1", MODEL, (7, 3, 0, 0));
    let second = simple_call(13, "req_2", MODEL, (11, 3, 0, 0));
    h.append_main(&first);
    h.append_main(&second[..second.len() / 2]);

    assert_eq!(input_total(&h.observe(&HookEvent::Stop, 14)), 7.0);

    h.append_main(&second[second.len() / 2..]);
    assert_eq!(input_total(&h.observe(&HookEvent::Stop, 15)), 11.0);

    h.append_main(&simple_call(16, "req_1", MODEL, (999, 9, 0, 0)));
    assert!(h.observe(&HookEvent::Stop, 17).metrics.is_none());
}

#[test]
fn rebuilding_the_same_window_yields_identical_requests_and_point_identities() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    prompt(&h, 11, "p1");
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 100, 20)));
    h.append_main(&simple_call(13, "req_2", "claude-unknown-9", (2, 1, 0, 0)));
    h.observe(&tool_start("t1", "Bash", None), 12);
    h.observe(&tool_end("t1", "Bash", None, false), 13);

    let snapshot = h.dir.path().join("snapshot");
    copy_dir(&h.state_dir(), &snapshot);

    let first = h.observe(&HookEvent::Stop, 14);
    fs::remove_dir_all(h.state_dir()).expect("reset");
    copy_dir(&snapshot, &h.state_dir());
    let second = h.observe(&HookEvent::Stop, 14);

    assert_eq!(first, second);
    let identities = point_identities(first.metrics.as_ref().expect("metrics"));
    assert!(!identities.is_empty());
    assert_eq!(
        identities,
        point_identities(second.metrics.as_ref().expect("metrics"))
    );
}

#[test]
fn distinct_windows_have_distinct_point_ids() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));
    let first = h.observe(&HookEvent::Stop, 13);
    h.observe(&HookEvent::UserPromptSubmit, 20);
    h.append_main(&simple_call(22, "req_2", MODEL, (7, 3, 0, 0)));
    let second = h.observe(&HookEvent::Stop, 23);

    let a = point_identities(first.metrics.as_ref().expect("metrics"));
    let b = point_identities(second.metrics.as_ref().expect("metrics"));
    assert!(a.iter().all(|x| b.iter().all(|y| x.point_id != y.point_id)));
}

#[test]
fn subagent_completing_after_the_parent_turn_uses_its_own_checkpoint_and_parents() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    prompt(&h, 11, "p1");
    h.append_subagent("a1", &simple_call(5, "pre_existing", MODEL, (900, 9, 0, 0)));
    h.observe(
        &HookEvent::SubagentStart {
            agent_id: "a1".to_string(),
            agent_type: "Explore".to_string(),
        },
        12,
    );
    h.observe(&tool_start("st1", "Read", Some("a1")), 13);
    h.observe(&tool_end("st1", "Read", Some("a1"), false), 14);
    h.append_main(&simple_call(15, "req_main", MODEL, (7, 3, 0, 0)));

    let parent = h.observe(&HookEvent::Stop, 16);
    let turn = spans_named(parent.traces.as_ref().expect("traces"), "claude_code.turn")[0].clone();
    assert!(
        spans_named(parent.traces.as_ref().expect("traces"), "execute_tool").is_empty(),
        "delegated tools wait for their subagent"
    );

    h.append_subagent("a1", &simple_call(20, "req_sub", MODEL, (13, 2, 0, 0)));
    let child = h.observe(
        &HookEvent::SubagentStop {
            agent_id: "a1".to_string(),
        },
        21,
    );
    assert_eq!(
        input_total(&child),
        13.0,
        "pre-start subagent history is skipped"
    );

    let traces = child.traces.as_ref().expect("traces");
    let agent = &spans_named(traces, "invoke_agent")[0];
    assert_eq!(agent.parent_span_id, turn.span_id);
    assert_eq!(agent.trace_id, turn.trace_id);
    let tool = &spans_named(traces, "execute_tool")[0];
    assert_eq!(tool.parent_span_id, agent.span_id);

    assert!(h
        .observe(
            &HookEvent::SubagentStop {
                agent_id: "a1".to_string()
            },
            22
        )
        .is_empty());
}

#[test]
fn subagent_without_an_observed_start_is_not_accounted() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_subagent("a9", &simple_call(20, "req_sub", MODEL, (13, 2, 0, 0)));
    assert!(h
        .observe(
            &HookEvent::SubagentStop {
                agent_id: "a9".to_string()
            },
            21
        )
        .is_empty());
}

#[test]
fn subagent_start_without_session_state_creates_nothing() {
    let h = Harness::new();
    let event = HookEvent::SubagentStart {
        agent_id: "a1".to_string(),
        agent_type: "Explore".to_string(),
    };
    assert!(h.observe(&event, 12).is_empty());
    assert!(!h.state_dir().exists());
}

#[test]
fn unsafe_session_ids_are_rejected_without_touching_the_filesystem() {
    let h = Harness::new();
    for id in [
        "",
        "..",
        ".",
        "../escape",
        "a/b",
        "a\\b",
        "a b",
        "x\0y",
        &"a".repeat(129),
    ] {
        for event in [HookEvent::UserPromptSubmit, HookEvent::Stop] {
            let result = h.try_observe_as(id, &event, 10);
            assert!(
                matches!(
                    result,
                    Err(ObserveError::State(StateError::InvalidSessionId))
                ),
                "{id:?} must be rejected"
            );
        }
    }
    assert!(!h.dir.path().join("state").exists());
    assert!(!h.dir.path().join("escape").exists());
}

#[test]
fn expired_sessions_are_swept_at_the_next_prompt_of_another_session() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    let other = h.state_dir().with_file_name("sess-2");

    let later = 10 + 8 * 24 * 3600;
    h.try_observe_as("sess-2", &HookEvent::UserPromptSubmit, later)
        .expect("other session");
    assert!(!h.state_dir().exists(), "expired sibling is swept");
    assert!(other.exists());
}

#[test]
fn an_incomplete_transcript_error_leaves_state_unchanged_for_retry() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    let backup = h.dir.path().join("moved.jsonl");
    fs::rename(&h.transcript, &backup).expect("move");
    assert!(matches!(
        h.try_observe(&HookEvent::Stop, 11),
        Err(ObserveError::Transcript(_))
    ));
    fs::rename(&backup, &h.transcript).expect("restore");
    h.append_main(&simple_call(12, "req_1", MODEL, (7, 3, 0, 0)));
    assert_eq!(input_total(&h.observe(&HookEvent::Stop, 13)), 7.0);
}

#[test]
fn subagent_usage_flushed_after_its_stop_is_counted_once_at_the_next_completion() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    prompt(&h, 11, "p1");
    h.observe(
        &HookEvent::SubagentStart {
            agent_id: "a1".to_string(),
            agent_type: "Explore".to_string(),
        },
        12,
    );
    let stop = h.observe(
        &HookEvent::SubagentStop {
            agent_id: "a1".to_string(),
        },
        14,
    );
    assert!(stop.metrics.is_none(), "nothing flushed yet");

    h.append_subagent("a1", &simple_call(15, "req_late", MODEL, (13, 2, 0, 0)));
    let parent = h.observe(&HookEvent::Stop, 16);
    assert_eq!(
        totals(&parent)[&(MODEL.to_string(), "input".to_string())],
        13.0
    );
    assert_eq!(
        spans_named(parent.traces.as_ref().expect("traces"), "chat").len(),
        1
    );

    let repeated = h.observe(&HookEvent::SessionEnd, 17);
    assert!(repeated.metrics.is_none(), "the call is counted once");
}

#[test]
fn main_usage_flushed_after_stop_still_yields_a_chat_span_under_the_closed_turn() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    prompt(&h, 11, "p1");
    let stop = h.observe(&HookEvent::Stop, 12);
    let turn = spans_named(stop.traces.as_ref().expect("traces"), "claude_code.turn")[0].clone();
    assert!(spans_named(stop.traces.as_ref().expect("traces"), "chat").is_empty());

    h.append_main(&simple_call(13, "req_late", MODEL, (7, 3, 0, 0)));
    let end = h.observe(&HookEvent::SessionEnd, 14);
    let chat = spans_named(end.traces.as_ref().expect("traces"), "chat");
    assert_eq!(chat.len(), 1);
    assert_eq!(chat[0].parent_span_id, turn.span_id);
    assert_eq!(chat[0].trace_id, turn.trace_id);
}
