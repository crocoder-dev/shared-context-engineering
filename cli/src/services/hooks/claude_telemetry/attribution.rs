#![allow(clippy::float_cmp)]

use std::fs;

use serde_json::json;

use super::hook_support::{git, Fixture, Receiver, Reply, SESSION};
use super::test_support::{points, spans, string_attr};

const REPOSITORY_ATTR: &str = "vcs.repository.url.full";

fn assert_attributed(receiver: &Receiver, repository_id: &str, session: &str) {
    let traces = receiver.traces();
    let metrics = receiver.metrics();
    assert!(!traces.is_empty() && !metrics.is_empty());
    let all_spans: Vec<_> = traces.iter().flat_map(spans).collect();
    assert!(!all_spans.is_empty());
    for span in &all_spans {
        assert_eq!(
            string_attr(&span.attributes, "session.id").as_deref(),
            Some(session),
            "{}",
            span.name
        );
        assert_eq!(
            string_attr(&span.attributes, "gen_ai.conversation.id").as_deref(),
            Some(session)
        );
        assert_eq!(
            string_attr(&span.attributes, REPOSITORY_ATTR).as_deref(),
            Some(repository_id)
        );
    }
    let all_points: Vec<_> = metrics.iter().flat_map(points).collect();
    assert!(!all_points.is_empty());
    for point in &all_points {
        assert_eq!(
            string_attr(&point.attributes, "session.id").as_deref(),
            Some(session),
            "{}",
            point.metric
        );
        assert_eq!(
            string_attr(&point.attributes, REPOSITORY_ATTR).as_deref(),
            Some(repository_id)
        );
    }
}

async fn run_session(fixture: &Fixture, receiver: &Receiver, project_dir: &str, cwd: &str) {
    let runtime = fixture.runtime(receiver, Some("1"));
    let fire = |event: &'static str, extra: serde_json::Value| {
        let payload = {
            let mut value: serde_json::Value =
                serde_json::from_str(&fixture.payload(event, &extra)).unwrap();
            value["cwd"] = json!(cwd);
            value.to_string()
        };
        let runtime = &runtime;
        async move {
            super::hook::observe_hook(
                runtime,
                &payload,
                Some(project_dir),
                None::<&crate::services::observability::traits::NoopLogger>,
            )
            .await;
        }
    };
    fire("UserPromptSubmit", json!({})).await;
    fixture.append_turn(1, "p1", "hello");
    fire(
        "PreToolUse",
        json!({"tool_name": "Read", "tool_use_id": "tu_1"}),
    )
    .await;
    fire(
        "PostToolUse",
        json!({"tool_name": "Read", "tool_use_id": "tu_1"}),
    )
    .await;
    fire("Stop", json!({})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_cwd_resolves_identity_from_the_project_directory() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let nested = fixture.repo.join("src/nested");
    run_session(
        &fixture,
        &receiver,
        &fixture.project_dir(),
        nested.to_str().unwrap(),
    )
    .await;
    assert_attributed(&receiver, &fixture.repository_id, SESSION);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_project_dir_resolves_the_same_git_root() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let nested = fixture.repo.join("src/nested");
    run_session(
        &fixture,
        &receiver,
        nested.to_str().unwrap(),
        &fixture.project_dir(),
    )
    .await;
    assert_attributed(&receiver, &fixture.repository_id, SESSION);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn linked_worktree_keeps_the_repository_identity() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    git(
        &fixture.repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.test",
            "commit",
            "--allow-empty",
            "-m",
            "init",
            "--quiet",
        ],
    );
    let worktree = fixture.dir.path().join("linked");
    git(
        &fixture.repo,
        &[
            "worktree",
            "add",
            "--detach",
            "--quiet",
            worktree.to_str().unwrap(),
        ],
    );
    assert!(worktree.join(".git").is_file());
    let worktree = worktree.canonicalize().unwrap();
    run_session(
        &fixture,
        &receiver,
        worktree.to_str().unwrap(),
        worktree.to_str().unwrap(),
    )
    .await;
    assert_attributed(&receiver, &fixture.repository_id, SESSION);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resumed_session_in_a_new_process_keeps_attribution_without_recounting() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    run_session(
        &fixture,
        &receiver,
        &fixture.project_dir(),
        &fixture.project_dir(),
    )
    .await;
    let first_totals: f64 = receiver
        .metrics()
        .iter()
        .flat_map(points)
        .filter(|point| point.metric == "claude_code.token.usage")
        .map(|point| point.value)
        .sum();

    let runtime = fixture.runtime(&receiver, Some("1"));
    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    fixture.fire(&runtime, "Stop", json!({})).await;
    let second_totals: f64 = receiver
        .metrics()
        .iter()
        .flat_map(points)
        .filter(|point| point.metric == "claude_code.token.usage")
        .map(|point| point.value)
        .sum();
    assert_eq!(first_totals, second_totals);
    assert_attributed(&receiver, &fixture.repository_id, SESSION);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subagent_spans_and_points_carry_session_and_repository() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    fixture.append_turn(1, "p1", "hello");
    fixture
        .fire(
            &runtime,
            "SubagentStart",
            json!({"agent_id": "a1", "agent_type": "general-purpose"}),
        )
        .await;
    let subagent = fixture
        .transcript
        .parent()
        .unwrap()
        .join(SESSION)
        .join("subagents")
        .join("agent-a1.jsonl");
    fs::create_dir_all(subagent.parent().unwrap()).unwrap();
    let at = (chrono::Utc::now() + chrono::Duration::seconds(3))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    fs::write(
        &subagent,
        format!(
            "{}\n",
            json!({
                "type": "assistant", "timestamp": at, "requestId": "req_sub",
                "message": {"role": "assistant", "model": super::hook_support::MODEL,
                    "content": [{"type": "text", "text": "x"}],
                    "usage": super::test_support::full_usage(7, 2, 0, 0)},
            })
        ),
    )
    .unwrap();
    fixture
        .fire(&runtime, "SubagentStop", json!({"agent_id": "a1"}))
        .await;
    fixture.fire(&runtime, "Stop", json!({})).await;

    assert_attributed(&receiver, &fixture.repository_id, SESSION);
    let names: Vec<String> = receiver
        .traces()
        .iter()
        .flat_map(spans)
        .map(|span| span.name)
        .collect();
    assert!(
        names.iter().any(|name| name.starts_with("invoke_agent")),
        "{names:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_exported_attribute_derives_from_git_identity_or_account_data() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    git(&fixture.repo, &["config", "user.name", "Sentinel Person"]);
    git(
        &fixture.repo,
        &["config", "user.email", "sentinel.person@example.test"],
    );
    run_session(
        &fixture,
        &receiver,
        &fixture.project_dir(),
        &fixture.project_dir(),
    )
    .await;
    assert!(!receiver.requests().is_empty());
    for request in receiver.requests() {
        let body = String::from_utf8_lossy(&request.body).to_string();
        assert!(!body.contains("Sentinel Person"));
        assert!(!body.contains("sentinel.person"));
        assert!(!body.contains("user_a"));
        assert!(!body.contains("workspace_a"));
    }
}
