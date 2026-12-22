use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::{
    run_claude_mutation_scope_from_payload_with_resolver, RECOVERY_AUTO_REPAIR_EVENT,
    RECOVERY_REPAIR_ABANDON_FAILED_EVENT,
};
use crate::services::error::CliError;
use crate::services::hooks::claude_model_resolver::ClaudeModelEvidence;
use crate::services::hooks::claude_mutation_scope::routes::{self, RouteTarget};
use crate::services::hooks::claude_mutation_scope::state::{self, AdapterState};
use crate::services::hooks::claude_mutation_scope::AttemptKey;
use crate::services::mutation_trace::runtime::resolve_git_dir;
use crate::services::observability::traits::Logger;

const SESSION: &str = "session-1";

#[derive(Clone, Debug, Eq, PartialEq)]
struct SeamCall {
    root: PathBuf,
    operation: String,
    scope_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct LogRecord {
    level: &'static str,
    event_id: String,
    fields: Vec<(String, String)>,
}

impl LogRecord {
    fn field(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Default)]
struct RecordingLogger {
    records: Mutex<Vec<LogRecord>>,
}

impl RecordingLogger {
    fn record(&self, level: &'static str, event_id: &str, fields: &[(&str, &str)]) {
        self.records.lock().unwrap().push(LogRecord {
            level,
            event_id: event_id.to_string(),
            fields: fields
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect(),
        });
    }
}

impl Logger for RecordingLogger {
    fn info(&self, event_id: &str, _: &str, fields: &[(&str, &str)], _: Option<&str>) {
        self.record("info", event_id, fields);
    }
    fn debug(&self, event_id: &str, _: &str, fields: &[(&str, &str)], _: Option<&str>) {
        self.record("debug", event_id, fields);
    }
    fn warn(&self, event_id: &str, _: &str, fields: &[(&str, &str)], _: Option<&str>) {
        self.record("warn", event_id, fields);
    }
    fn error(&self, event_id: &str, _: &str, fields: &[(&str, &str)], _: Option<&str>) {
        self.record("error", event_id, fields);
    }
    fn log_cli_error(&self, _: &CliError, _: Option<&str>) {}
}

struct Harness {
    _root: tempfile::TempDir,
    _outside: tempfile::TempDir,
    repo_a: PathBuf,
    nested_b: PathBuf,
    outside: PathBuf,
    calls: Mutex<Vec<SeamCall>>,
    attempted: Mutex<Vec<SeamCall>>,
    failing_operations: Mutex<Vec<&'static str>>,
    failing_scopes: Mutex<Vec<String>>,
    allocate_during_abandon: Mutex<Option<AttemptKey>>,
    logger: RecordingLogger,
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed in {}", dir.display());
}

impl Harness {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let outside = tempfile::tempdir().expect("outside temp dir");
        let repo_a = root
            .path()
            .canonicalize()
            .expect("canonical root")
            .join("repoA");
        let nested_b = repo_a.join("nestedB");
        for repo in [&repo_a, &nested_b] {
            std::fs::create_dir_all(repo).expect("mkdir");
            git(repo, &["init", "--quiet"]);
        }
        Harness {
            repo_a,
            nested_b,
            outside: outside.path().canonicalize().expect("canonical outside"),
            _root: root,
            _outside: outside,
            calls: Mutex::new(Vec::new()),
            attempted: Mutex::new(Vec::new()),
            failing_operations: Mutex::new(Vec::new()),
            failing_scopes: Mutex::new(Vec::new()),
            allocate_during_abandon: Mutex::new(None),
            logger: RecordingLogger::default(),
        }
    }

    async fn send_with_project_dir(
        &self,
        project_dir: Option<&Path>,
        payload: Value,
    ) -> Result<String> {
        let resolver = async |dir: &str| resolve_git_dir(Path::new(dir)).await;
        let model_state = async |_: &Path, _: &ClaudeModelEvidence| Ok(None);
        let seam = async |root: &Path, payload: &str, _: Option<&RecordingLogger>| {
            let parsed: Value = serde_json::from_str(payload).expect("seam payload is JSON");
            let seam_call = SeamCall {
                root: root.to_path_buf(),
                operation: parsed["operation"].as_str().expect("operation").to_string(),
                scope_id: parsed["scope_id"].as_str().map(str::to_string),
            };
            self.attempted.lock().unwrap().push(seam_call.clone());
            let operation_fails = self
                .failing_operations
                .lock()
                .unwrap()
                .contains(&seam_call.operation.as_str());
            let scope_fails = seam_call
                .scope_id
                .as_ref()
                .is_some_and(|scope| self.failing_scopes.lock().unwrap().contains(scope));
            if operation_fails || scope_fails {
                return Err(anyhow!("injected seam failure for {}", seam_call.operation));
            }
            if seam_call.operation == "abandon" {
                let interleaved = self.allocate_during_abandon.lock().unwrap().take();
                if let Some(key) = interleaved {
                    state::allocate_attempt(&root.join(".git"), &key, "Write")
                        .await
                        .expect("interleaved allocation");
                }
            }
            self.calls.lock().unwrap().push(seam_call);
            Ok(String::new())
        };
        run_claude_mutation_scope_from_payload_with_resolver(
            &payload.to_string(),
            Some(&self.logger),
            project_dir.and_then(Path::to_str),
            &resolver,
            &model_state,
            &seam,
        )
        .await
    }

    async fn send(&self, payload: Value) -> Result<String> {
        self.send_with_project_dir(Some(&self.repo_a.clone()), payload)
            .await
    }

    fn take_calls(&self) -> Vec<SeamCall> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    fn fail(&self, operation: &'static str) {
        self.failing_operations.lock().unwrap().push(operation);
    }

    fn heal(&self) {
        self.failing_operations.lock().unwrap().clear();
        self.failing_scopes.lock().unwrap().clear();
    }

    fn fail_scope(&self, scope_id: &str) {
        self.failing_scopes
            .lock()
            .unwrap()
            .push(scope_id.to_string());
    }

    fn take_attempted(&self) -> Vec<SeamCall> {
        std::mem::take(&mut *self.attempted.lock().unwrap())
    }

    fn repair_events(&self) -> Vec<LogRecord> {
        self.logger
            .records
            .lock()
            .unwrap()
            .iter()
            .filter(|record| record.event_id == RECOVERY_AUTO_REPAIR_EVENT)
            .cloned()
            .collect()
    }

    fn anchor(&self) -> PathBuf {
        self.repo_a.join(".git")
    }

    async fn state_of(&self, repo: &Path) -> AdapterState {
        state::read_state(&repo.join(".git"))
            .await
            .expect("state reads")
    }

    async fn route_count(&self) -> usize {
        routes::read_routes(&self.anchor())
            .await
            .expect("routes read")
            .routes
            .len()
    }
}

fn tool_event(event: &str, agent: Option<&str>, tool_use_id: &str, cwd: &Path) -> Value {
    json!({
        "hook_event_name": event,
        "session_id": SESSION,
        "agent_id": agent,
        "cwd": cwd.to_str().unwrap(),
        "tool_name": "Write",
        "tool_use_id": tool_use_id,
        "tool_input": {},
    })
}

fn pre(agent: Option<&str>, tool_use_id: &str, cwd: &Path) -> Value {
    tool_event("PreToolUse", agent, tool_use_id, cwd)
}

fn post(agent: Option<&str>, tool_use_id: &str, cwd: &Path) -> Value {
    tool_event("PostToolUse", agent, tool_use_id, cwd)
}

fn session_event(event: &str, cwd: &Path) -> Value {
    json!({ "hook_event_name": event, "session_id": SESSION, "cwd": cwd.to_str().unwrap() })
}

fn started_scope(calls: &[SeamCall]) -> String {
    let [call] = calls else {
        panic!("expected exactly one start call, got {calls:?}");
    };
    assert_eq!(call.operation, "start");
    call.scope_id.clone().expect("start carries a scope id")
}

fn call(root: &Path, operation: &str, scope_id: &str) -> SeamCall {
    SeamCall {
        root: root.to_path_buf(),
        operation: operation.to_string(),
        scope_id: Some(scope_id.to_string()),
    }
}

#[tokio::test]
async fn post_tool_use_from_a_nested_repository_closes_the_attempt_in_the_original_repository() {
    let h = Harness::new();
    assert_eq!(h.send(pre(None, "t1", &h.repo_a)).await.unwrap(), "");
    let scope = started_scope(&h.take_calls());

    h.send(post(None, "t1", &h.nested_b)).await.unwrap();

    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "close", &scope)]);
    assert!(h.state_of(&h.repo_a).await.attempts.is_empty());
    assert!(!state::state_path(&h.nested_b.join(".git")).exists());
    assert_eq!(h.route_count().await, 0);
}

#[tokio::test]
async fn pre_tool_use_in_a_removed_subdirectory_closes_through_the_canonical_worktree_root() {
    let h = Harness::new();
    let subdirectory = h.repo_a.join("src").join("deep");
    std::fs::create_dir_all(&subdirectory).expect("mkdir");

    h.send(pre(None, "t1", &subdirectory)).await.unwrap();
    let calls = h.take_calls();
    let scope = started_scope(&calls);
    assert_eq!(calls[0].root, h.repo_a);
    let route = routes::load_route(
        &h.anchor(),
        &AttemptKey {
            session_id: SESSION.to_string(),
            agent_id: None,
            tool_use_id: "t1".to_string(),
        },
    )
    .await
    .unwrap()
    .expect("route persisted before start");
    assert_eq!(route.checkout_path, h.repo_a);

    std::fs::remove_dir_all(h.repo_a.join("src")).expect("remove subdirectory");
    h.send(post(None, "t1", &subdirectory)).await.unwrap();

    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "close", &scope)]);
    assert!(h.state_of(&h.repo_a).await.attempts.is_empty());
    assert_eq!(h.route_count().await, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn an_unsyncable_route_directory_denies_pre_tool_use_and_the_visible_route_is_retired() {
    use std::os::unix::fs::PermissionsExt;

    let h = Harness::new();
    let route_dir = h.anchor().join("sce");
    std::fs::create_dir_all(&route_dir).expect("mkdir");
    let set_mode = |mode: u32| {
        std::fs::set_permissions(&route_dir, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    set_mode(0o300);
    if std::fs::File::open(&route_dir).is_ok() {
        set_mode(0o700);
        return;
    }

    let response = h.send(pre(None, "t1", &h.repo_a)).await.unwrap();
    set_mode(0o700);

    let decision: Value = serde_json::from_str(&response).expect("deny JSON");
    assert_eq!(decision["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(h.take_calls().is_empty());
    assert!(h.state_of(&h.repo_a).await.attempts.is_empty());
    assert_eq!(h.route_count().await, 1);

    h.send(session_event("Stop", &h.repo_a)).await.unwrap();
    assert!(h.take_calls().is_empty());
    assert_eq!(h.route_count().await, 0);
}

#[tokio::test]
async fn concurrent_tools_in_two_repositories_close_only_their_own_attempts_in_reverse_order() {
    let h = Harness::new();
    h.send(pre(None, "t1", &h.repo_a)).await.unwrap();
    let main_a = started_scope(&h.take_calls());
    h.send(pre(None, "t2", &h.nested_b)).await.unwrap();
    let main_b = started_scope(&h.take_calls());
    h.send(pre(Some("sub"), "t1", &h.nested_b)).await.unwrap();
    let sub_b = started_scope(&h.take_calls());

    h.send(post(Some("sub"), "t1", &h.repo_a)).await.unwrap();
    h.send(post(None, "t2", &h.repo_a)).await.unwrap();
    assert_eq!(
        h.take_calls(),
        vec![
            call(&h.nested_b, "close", &sub_b),
            call(&h.nested_b, "close", &main_b),
        ]
    );
    let remaining = h.state_of(&h.repo_a).await.attempts;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].scope_id, main_a);

    h.send(post(None, "t1", &h.nested_b)).await.unwrap();
    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "close", &main_a)]);
    assert_eq!(h.route_count().await, 0);
}

#[tokio::test]
async fn failure_and_permission_denial_terminate_through_the_original_route() {
    let h = Harness::new();
    h.send(pre(None, "t1", &h.repo_a)).await.unwrap();
    let failed = started_scope(&h.take_calls());
    h.send(pre(None, "t2", &h.repo_a)).await.unwrap();
    let denied = started_scope(&h.take_calls());

    h.send(tool_event("PostToolUseFailure", None, "t1", &h.nested_b))
        .await
        .unwrap();
    h.send(tool_event("PermissionDenied", None, "t2", &h.nested_b))
        .await
        .unwrap();

    assert_eq!(
        h.take_calls(),
        vec![
            call(&h.repo_a, "close", &failed),
            call(&h.repo_a, "abandon", &denied),
        ]
    );
    let state_a = h.state_of(&h.repo_a).await;
    assert!(state_a.attempts.is_empty());
    assert!(state_a.recovery_pending);
    assert!(!state::state_path(&h.nested_b.join(".git")).exists());
    assert_eq!(h.route_count().await, 0);
}

#[tokio::test]
async fn stop_and_subagent_stop_retire_only_their_own_routed_attempts() {
    let h = Harness::new();
    h.send(pre(None, "t1", &h.repo_a)).await.unwrap();
    let main = started_scope(&h.take_calls());
    h.send(pre(Some("sub"), "t1", &h.repo_a)).await.unwrap();
    let sub = started_scope(&h.take_calls());

    h.send(session_event("Stop", &h.nested_b)).await.unwrap();
    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "abandon", &main)]);
    assert_eq!(h.route_count().await, 1);

    let subagent_stop = json!({
        "hook_event_name": "SubagentStop",
        "session_id": SESSION,
        "agent_id": "sub",
        "cwd": h.outside.to_str().unwrap(),
    });
    h.send(subagent_stop).await.unwrap();
    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "abandon", &sub)]);
    assert!(h.state_of(&h.repo_a).await.attempts.is_empty());
    assert_eq!(h.route_count().await, 0);
}

#[tokio::test]
async fn failed_abandon_keeps_the_route_so_session_end_can_retry() {
    let h = Harness::new();
    h.send(pre(None, "t1", &h.repo_a)).await.unwrap();
    let scope = started_scope(&h.take_calls());

    h.fail("abandon");
    assert!(h.send(session_event("Stop", &h.nested_b)).await.is_err());
    assert_eq!(h.route_count().await, 1);
    assert_eq!(h.state_of(&h.repo_a).await.attempts.len(), 1);

    h.heal();
    h.send(session_event("SessionEnd", &h.outside))
        .await
        .unwrap();
    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "abandon", &scope)]);
    assert!(h.state_of(&h.repo_a).await.attempts.is_empty());
    assert_eq!(h.route_count().await, 0);
}

#[tokio::test]
async fn worktree_remove_retires_routes_into_the_removed_worktree_only() {
    let h = Harness::new();
    git(&h.repo_a, &["config", "user.name", "SCE Test"]);
    git(&h.repo_a, &["config", "user.email", "t@example.invalid"]);
    git(&h.repo_a, &["commit", "--allow-empty", "-q", "-m", "init"]);
    let worktree = h.outside.join("wt");
    git(
        &h.repo_a,
        &["worktree", "add", "-q", worktree.to_str().unwrap()],
    );
    h.send(pre(None, "t1", &worktree)).await.unwrap();
    let in_worktree = started_scope(&h.take_calls());
    h.send(pre(None, "t2", &h.repo_a)).await.unwrap();
    started_scope(&h.take_calls());

    let worktree_remove = json!({
        "hook_event_name": "WorktreeRemove",
        "session_id": SESSION,
        "worktree_path": worktree.to_str().unwrap(),
    });
    h.send(worktree_remove).await.unwrap();

    assert_eq!(
        h.take_calls(),
        vec![call(&worktree, "abandon", &in_worktree)]
    );
    let remaining = routes::routes_for_session(&h.anchor(), SESSION)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].tool_use_id, "t2");
    assert_eq!(h.state_of(&h.repo_a).await.attempts.len(), 1);
}

#[tokio::test]
async fn post_tool_use_outside_every_repository_still_closes_through_the_route() {
    let h = Harness::new();
    h.send(pre(None, "t1", &h.repo_a)).await.unwrap();
    let scope = started_scope(&h.take_calls());

    h.send(post(None, "t1", &h.outside)).await.unwrap();

    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "close", &scope)]);
    assert_eq!(h.route_count().await, 0);
}

#[tokio::test]
async fn a_missing_route_never_closes_a_routed_attempt_but_legacy_attempts_close_by_cwd() {
    let h = Harness::new();
    h.send(pre(None, "routed", &h.repo_a)).await.unwrap();
    let routed_scope = started_scope(&h.take_calls());
    let route = routes::load_route(
        &h.anchor(),
        &AttemptKey {
            session_id: SESSION.to_string(),
            agent_id: None,
            tool_use_id: "routed".to_string(),
        },
    )
    .await
    .unwrap()
    .expect("route persisted before start");
    lose_route(&h, "routed", &route).await;

    let legacy_scope = "cc-tool-v1|legacy";
    let mut seeded = h.state_of(&h.repo_a).await;
    let mut legacy = seeded.attempts[0].clone();
    legacy.scope_id = legacy_scope.to_string();
    legacy.tool_use_id = "legacy".to_string();
    seeded.attempts.push(legacy);
    let mut on_disk = serde_json::to_value(&seeded).unwrap();
    on_disk["attempts"][1]
        .as_object_mut()
        .unwrap()
        .remove("routed");
    std::fs::write(
        state::state_path(&h.anchor()),
        serde_json::to_vec(&on_disk).unwrap(),
    )
    .unwrap();

    h.send(post(None, "routed", &h.repo_a)).await.unwrap();
    h.send(post(None, "legacy", &h.repo_a)).await.unwrap();

    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "close", legacy_scope)]);
    let remaining = h.state_of(&h.repo_a).await.attempts;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].scope_id, routed_scope);
}

async fn lose_route(h: &Harness, tool_use_id: &str, route: &RouteTarget) {
    let key = AttemptKey {
        session_id: SESSION.to_string(),
        agent_id: None,
        tool_use_id: tool_use_id.to_string(),
    };
    routes::remove_route(&h.anchor(), &key, route)
        .await
        .expect("route removal");
}

#[tokio::test]
async fn an_unresolvable_route_anchor_denies_pre_tool_use_before_any_start() {
    let h = Harness::new();

    let unset = h
        .send_with_project_dir(None, pre(None, "t1", &h.repo_a))
        .await
        .unwrap();
    let outside = h
        .send_with_project_dir(Some(&h.outside.clone()), pre(None, "t2", &h.repo_a))
        .await
        .unwrap();

    for response in [unset, outside] {
        let decision: Value = serde_json::from_str(&response).expect("deny JSON");
        assert_eq!(decision["hookSpecificOutput"]["permissionDecision"], "deny");
    }
    assert!(h.take_calls().is_empty());
    assert!(h.state_of(&h.repo_a).await.attempts.is_empty());
    assert_eq!(h.route_count().await, 0);
}

fn is_deny(response: &str) -> bool {
    serde_json::from_str::<Value>(response)
        .is_ok_and(|decision| decision["hookSpecificOutput"]["permissionDecision"] == "deny")
}

fn key(tool_use_id: &str) -> AttemptKey {
    AttemptKey {
        session_id: SESSION.to_string(),
        agent_id: None,
        tool_use_id: tool_use_id.to_string(),
    }
}

async fn block_on_pending_abandon(h: &Harness, tool_use_ids: &[&str]) -> Vec<String> {
    let mut scopes = Vec::new();
    for tool_use_id in tool_use_ids {
        assert_eq!(h.send(pre(None, tool_use_id, &h.repo_a)).await.unwrap(), "");
        scopes.push(started_scope(&h.take_calls()));
    }
    h.fail("abandon");
    assert!(h.send(session_event("Stop", &h.repo_a)).await.is_err());
    h.heal();
    h.take_calls();
    h.take_attempted();

    let blocked = h.state_of(&h.repo_a).await;
    assert!(blocked.is_blocked_only_by_pending_abandon());
    scopes
}

#[tokio::test]
async fn healthy_pre_tool_use_never_attempts_recovery_repair() {
    let h = Harness::new();
    h.send(pre(None, "t1", &h.repo_a)).await.unwrap();
    started_scope(&h.take_calls());

    assert_eq!(h.send(pre(None, "t2", &h.repo_a)).await.unwrap(), "");

    started_scope(&h.take_calls());
    assert!(h.repair_events().is_empty());
    assert!(!h.state_of(&h.repo_a).await.recovery_pending);
}

#[tokio::test]
async fn pending_abandon_recovery_repairs_itself_and_admits_the_original_tool() {
    let h = Harness::new();
    let stale = block_on_pending_abandon(&h, &["t1", "t2"]).await;

    let response = h.send(pre(None, "t3", &h.repo_a)).await.unwrap();

    assert_eq!(response, "", "successful recovery must be invisible");
    let calls = h.take_calls();
    assert_eq!(
        calls[..2],
        [
            call(&h.repo_a, "abandon", &stale[0]),
            call(&h.repo_a, "abandon", &stale[1]),
        ]
    );
    let admitted = started_scope(&calls[2..]);
    let recovered = h.state_of(&h.repo_a).await;
    assert!(!recovered.recovery_pending);
    assert_eq!(recovered.attempts.len(), 1);
    assert_eq!(recovered.attempts[0].scope_id, admitted);
    assert_eq!(recovered.attempts[0].phase, state::AttemptPhase::Active);

    let [event] = &h.repair_events()[..] else {
        panic!("expected one repair event, got {:?}", h.repair_events());
    };
    assert_eq!(event.level, "info");
    assert_eq!(event.field("outcome"), Some("recovered"));
    assert_eq!(event.field("repair_result"), Some("repaired"));
    assert_eq!(event.field("attempts_before"), Some("2"));
    assert!(event.field("duration_ms").is_some());
}

#[tokio::test]
async fn automatic_repair_never_abandons_live_or_uncertain_attempts() {
    let h = Harness::new();
    h.send(pre(None, "active", &h.repo_a)).await.unwrap();
    started_scope(&h.take_calls());
    h.send(pre(None, "denied", &h.repo_a)).await.unwrap();
    started_scope(&h.take_calls());
    state::allocate_attempt(&h.anchor(), &key("pending-start"), "Write")
        .await
        .unwrap();
    h.fail("abandon");
    assert!(h
        .send(tool_event("PermissionDenied", None, "denied", &h.repo_a))
        .await
        .is_err());
    h.heal();
    h.take_attempted();
    let before = h.state_of(&h.repo_a).await;
    assert!(before.recovery_pending);
    assert_eq!(
        before
            .attempts
            .iter()
            .map(|attempt| attempt.phase)
            .collect::<Vec<_>>(),
        [
            state::AttemptPhase::Active,
            state::AttemptPhase::PendingAbandon,
            state::AttemptPhase::PendingStart,
        ]
    );

    let response = h.send(pre(None, "next", &h.repo_a)).await.unwrap();

    assert!(is_deny(&response));
    assert!(h.take_attempted().is_empty());
    assert_eq!(h.state_of(&h.repo_a).await, before);
    assert!(h.repair_events().is_empty());
}

#[tokio::test]
async fn failed_automatic_repair_keeps_recovery_armed_and_denies() {
    let h = Harness::new();
    let stale = block_on_pending_abandon(&h, &["t1"]).await;
    let before = h.state_of(&h.repo_a).await;
    let routes_before = h.route_count().await;
    h.fail("abandon");

    let response = h.send(pre(None, "t2", &h.repo_a)).await.unwrap();

    assert!(is_deny(&response));
    assert_eq!(
        h.take_attempted(),
        vec![call(&h.repo_a, "abandon", &stale[0])]
    );
    assert_eq!(h.state_of(&h.repo_a).await, before);
    assert_eq!(h.route_count().await, routes_before);
    let [event] = &h.repair_events()[..] else {
        panic!("expected one repair event, got {:?}", h.repair_events());
    };
    assert_eq!(event.level, "warn");
    assert_eq!(event.field("outcome"), Some("still_blocked"));
    assert_eq!(event.field("repair_result"), Some("no_op"));
    assert_eq!(event.field("attempts_remaining"), Some("1"));
    assert!(h
        .logger
        .records
        .lock()
        .unwrap()
        .iter()
        .any(
            |record| record.event_id == RECOVERY_REPAIR_ABANDON_FAILED_EVENT
                && record.field("scope_id") == Some(stale[0].as_str())
        ));
}

#[tokio::test]
async fn partially_repaired_recovery_is_completed_by_the_next_pre_tool_use() {
    let h = Harness::new();
    let stale = block_on_pending_abandon(&h, &["t1", "t2"]).await;
    h.fail_scope(&stale[1]);

    assert!(is_deny(&h.send(pre(None, "t3", &h.repo_a)).await.unwrap()));
    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "abandon", &stale[0])]);
    let partial = h.state_of(&h.repo_a).await;
    assert!(partial.recovery_pending);
    assert_eq!(partial.attempts.len(), 1);
    assert_eq!(partial.attempts[0].scope_id, stale[1]);
    assert_eq!(
        partial.attempts[0].phase,
        state::AttemptPhase::PendingAbandon
    );

    h.heal();
    assert_eq!(h.send(pre(None, "t4", &h.repo_a)).await.unwrap(), "");

    let calls = h.take_calls();
    assert_eq!(calls[0], call(&h.repo_a, "abandon", &stale[1]));
    started_scope(&calls[1..]);
    assert!(!h.state_of(&h.repo_a).await.recovery_pending);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_pre_tool_uses_repair_the_same_state_safely() {
    let h = Harness::new();
    let stale = block_on_pending_abandon(&h, &["t1", "t2"]).await;

    let (first, second) = tokio::join!(
        h.send(pre(None, "t3", &h.repo_a)),
        h.send(pre(None, "t4", &h.repo_a)),
    );

    assert_eq!(first.unwrap(), "");
    assert_eq!(second.unwrap(), "");
    let calls = h.take_calls();
    assert!(calls
        .iter()
        .filter(|seam_call| seam_call.operation == "abandon")
        .all(|seam_call| stale.contains(seam_call.scope_id.as_ref().unwrap())));
    let started: Vec<_> = calls
        .iter()
        .filter(|seam_call| seam_call.operation == "start")
        .collect();
    assert_eq!(started.len(), 2);
    let recovered = h.state_of(&h.repo_a).await;
    assert!(!recovered.recovery_pending);
    let mut admitted: Vec<_> = recovered
        .attempts
        .iter()
        .map(|attempt| (attempt.tool_use_id.as_str(), attempt.phase))
        .collect();
    admitted.sort_unstable_by_key(|(tool_use_id, _)| *tool_use_id);
    assert_eq!(
        admitted,
        [
            ("t3", state::AttemptPhase::Active),
            ("t4", state::AttemptPhase::Active),
        ]
    );
}

#[tokio::test]
async fn an_attempt_admitted_during_repair_keeps_recovery_armed_and_is_never_abandoned() {
    let h = Harness::new();
    let stale = block_on_pending_abandon(&h, &["t1"]).await;
    *h.allocate_during_abandon.lock().unwrap() = Some(key("concurrent"));

    assert!(is_deny(&h.send(pre(None, "t2", &h.repo_a)).await.unwrap()));

    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "abandon", &stale[0])]);
    let after = h.state_of(&h.repo_a).await;
    assert!(after.recovery_pending);
    assert_eq!(after.attempts.len(), 1);
    assert_eq!(after.attempts[0].tool_use_id, "concurrent");
    assert_eq!(after.attempts[0].phase, state::AttemptPhase::PendingStart);
    h.take_attempted();

    assert!(is_deny(&h.send(pre(None, "t3", &h.repo_a)).await.unwrap()));
    assert!(h.take_attempted().is_empty());
    assert_eq!(h.state_of(&h.repo_a).await, after);
}

#[tokio::test]
async fn failed_repair_is_attempted_once_per_pre_tool_use() {
    let h = Harness::new();
    let stale = block_on_pending_abandon(&h, &["t1"]).await;
    h.fail("abandon");

    for tool_use_id in ["t2", "t3", "t4"] {
        assert!(is_deny(
            &h.send(pre(None, tool_use_id, &h.repo_a)).await.unwrap()
        ));
        assert_eq!(
            h.take_attempted(),
            vec![call(&h.repo_a, "abandon", &stale[0])]
        );
    }
    assert_eq!(h.repair_events().len(), 3);
}

#[tokio::test]
async fn failed_flush_is_attempted_once_per_pre_tool_use() {
    let h = Harness::new();
    h.send(pre(None, "t1", &h.repo_a)).await.unwrap();
    started_scope(&h.take_calls());
    h.send(tool_event("PermissionDenied", None, "t1", &h.repo_a))
        .await
        .unwrap();
    h.take_attempted();
    h.fail("flush");

    for tool_use_id in ["t2", "t3"] {
        assert!(is_deny(
            &h.send(pre(None, tool_use_id, &h.repo_a)).await.unwrap()
        ));
        let flush = SeamCall {
            root: h.repo_a.clone(),
            operation: "flush".to_string(),
            scope_id: None,
        };
        assert_eq!(h.take_attempted(), vec![flush]);
    }
    assert!(h.state_of(&h.repo_a).await.recovery_pending);
    assert!(h.repair_events().is_empty());
}

async fn send_through_runtime(
    h: &Harness,
    db_path: &Path,
    fail_abandon: bool,
    payload: Value,
) -> Result<String> {
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::hooks::mutation_scope::{
        drive_mutation_scope, parse_mutation_scope_payload, MutationScopePayload,
    };
    use crate::services::mutation_trace::runtime::{
        abandon_scope, coordinate, AdvisoryReport, AdvisorySeverity,
    };

    let resolver = async |dir: &str| resolve_git_dir(Path::new(dir)).await;
    let model_state = async |_: &Path, _: &ClaudeModelEvidence| Ok(None);
    let seam = async |root: &Path, payload: &str, logger: Option<&RecordingLogger>| {
        let parsed = parse_mutation_scope_payload(payload)?;
        if fail_abandon && matches!(parsed, MutationScopePayload::Abandon { .. }) {
            return Err(anyhow!("injected abandon failure"));
        }
        drive_mutation_scope(
            root,
            parsed,
            logger,
            &mut std::io::sink(),
            async |root, boundary| {
                coordinate(root, boundary, async || {
                    RepositoryAgentTraceDb::new_at(db_path).await
                })
                .await
            },
            async |root, scope| {
                abandon_scope(root, scope, async || {
                    RepositoryAgentTraceDb::new_at(db_path).await
                })
                .await
            },
            |_| AdvisoryReport {
                outcome: "no_action",
                severity: AdvisorySeverity::Debug,
                recommendation: None,
                warning: None,
                diagnostic: None,
            },
        )
        .await
    };
    run_claude_mutation_scope_from_payload_with_resolver(
        &payload.to_string(),
        Some(&h.logger),
        h.repo_a.to_str(),
        &resolver,
        &model_state,
        &seam,
    )
    .await
}

#[derive(Debug, PartialEq, Eq)]
struct EventRow {
    boundary_kind: String,
    boundary_scope_id: Option<String>,
    attribution_kind: String,
    attribution_scope_id: Option<String>,
    before_tree: String,
    after_tree: String,
}

fn tree_entries(repo: &Path, tree: &str) -> Vec<String> {
    let output = std::process::Command::new("git")
        .args(["ls-tree", "--name-only", tree])
        .current_dir(repo)
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git ls-tree {tree} failed");
    String::from_utf8(output.stdout)
        .expect("utf-8 tree listing")
        .lines()
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn automatic_repair_discards_the_uncertain_interval_without_duplicate_evidence() {
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;

    let h = Harness::new();
    std::fs::remove_dir_all(&h.nested_b).expect("snapshots cannot stage an empty nested repo");
    git(&h.repo_a, &["config", "user.name", "SCE Test"]);
    git(&h.repo_a, &["config", "user.email", "t@example.invalid"]);
    git(&h.repo_a, &["commit", "--allow-empty", "-q", "-m", "init"]);
    let db_dir = tempfile::tempdir().expect("db dir");
    let db_path = db_dir.path().join("agent-trace.db");
    let write = |name: &str| std::fs::write(h.repo_a.join(name), name).expect("write file");

    let admitted = send_through_runtime(&h, &db_path, false, pre(None, "stale", &h.repo_a))
        .await
        .unwrap();
    assert_eq!(admitted, "");
    write("by-stale-tool");
    assert!(
        send_through_runtime(&h, &db_path, true, session_event("Stop", &h.repo_a))
            .await
            .is_err()
    );
    write("unobserved");
    assert!(h
        .state_of(&h.repo_a)
        .await
        .is_blocked_only_by_pending_abandon());
    let stale = h.state_of(&h.repo_a).await.attempts[0].scope_id.clone();

    let response = send_through_runtime(&h, &db_path, false, pre(None, "next", &h.repo_a))
        .await
        .unwrap();
    assert_eq!(response, "");
    let next = h.state_of(&h.repo_a).await.attempts[0].scope_id.clone();
    write("by-next-tool");
    send_through_runtime(&h, &db_path, false, post(None, "next", &h.repo_a))
        .await
        .unwrap();

    let settled = h.state_of(&h.repo_a).await;
    assert!(!settled.recovery_pending);
    assert!(settled.attempts.is_empty());

    let db = RepositoryAgentTraceDb::new_at(&db_path).await.unwrap();
    let statuses = db
        .query_map(
            "SELECT scope_id, status FROM mutation_trace_scopes ORDER BY scope_id",
            (),
            |row| Ok((row.get::<String>(0)?, row.get::<String>(1)?)),
        )
        .await
        .unwrap();
    let mut expected = vec![
        (stale.clone(), "abandoned".to_string()),
        (next.clone(), "closed".to_string()),
    ];
    expected.sort();
    assert_eq!(statuses, expected);

    let events = db
        .query_map(
            "SELECT boundary_kind, boundary_scope_id, attribution_kind, attribution_scope_id,
                    before_tree, after_tree
             FROM mutation_trace_events ORDER BY revision",
            (),
            |row| {
                Ok(EventRow {
                    boundary_kind: row.get(0)?,
                    boundary_scope_id: row.get(1)?,
                    attribution_kind: row.get(2)?,
                    attribution_scope_id: row.get(3)?,
                    before_tree: row.get(4)?,
                    after_tree: row.get(5)?,
                })
            },
        )
        .await
        .unwrap();
    let [close] = &events[..] else {
        panic!("expected only the successor's close event, got {events:#?}");
    };
    assert_eq!(close.boundary_kind, "close");
    assert_eq!(close.boundary_scope_id.as_deref(), Some(next.as_str()));
    assert_eq!(close.attribution_kind, "ai_exclusive");
    assert_eq!(close.attribution_scope_id.as_deref(), Some(next.as_str()));
    assert_eq!(
        tree_entries(&h.repo_a, &close.before_tree),
        ["by-stale-tool", "unobserved"],
        "the uncertain interval is rebaselined away before the successor's scope"
    );
    assert_eq!(
        tree_entries(&h.repo_a, &close.after_tree),
        ["by-next-tool", "by-stale-tool", "unobserved"]
    );
}

#[tokio::test]
async fn policy_blocked_bash_is_denied_before_any_attempt_route_or_scope() {
    let h = Harness::new();
    std::fs::create_dir_all(h.repo_a.join(".sce")).expect("mkdir");
    std::fs::write(
        h.repo_a.join(".sce/config.json"),
        json!({ "policies": { "bash": { "custom": [{
            "id": "no-tool",
            "match": { "argv_prefix": ["blocked-tool"] },
            "message": "Use the allowed tool."
        }] } } })
        .to_string(),
    )
    .expect("write config");
    let bash = |tool_use_id: &str, command: &str| {
        let mut payload = pre(None, tool_use_id, &h.repo_a);
        payload["tool_name"] = json!("Bash");
        payload["tool_input"] = json!({ "command": command });
        payload
    };

    let response = h.send(bash("t1", "blocked-tool run")).await.unwrap();
    assert!(is_deny(&response));
    assert!(response.contains("Use the allowed tool."), "{response}");
    assert!(h.take_attempted().is_empty());
    assert!(h.state_of(&h.repo_a).await.attempts.is_empty());
    assert_eq!(h.route_count().await, 0);

    assert_eq!(h.send(bash("t2", "allowed-tool")).await.unwrap(), "");
    started_scope(&h.take_calls());
}

#[tokio::test]
async fn tool_batch_retires_only_its_own_calls_that_never_reached_a_terminal_event() {
    let h = Harness::new();
    h.send(pre(None, "done", &h.repo_a)).await.unwrap();
    h.send(post(None, "done", &h.repo_a)).await.unwrap();
    h.take_calls();
    h.send(pre(None, "blocked", &h.repo_a)).await.unwrap();
    let blocked = started_scope(&h.take_calls());
    h.send(pre(Some("sub"), "live", &h.repo_a)).await.unwrap();
    let live = started_scope(&h.take_calls());

    h.send(json!({
        "hook_event_name": "PostToolBatch",
        "session_id": SESSION,
        "cwd": h.repo_a.to_str().unwrap(),
        "tool_calls": [
            { "tool_name": "Write", "tool_use_id": "done", "tool_input": {}, "tool_response": "ok" },
            { "tool_name": "Bash", "tool_use_id": "blocked", "tool_input": {}, "tool_response": "denied" },
        ],
    }))
    .await
    .unwrap();

    assert_eq!(h.take_calls(), vec![call(&h.repo_a, "abandon", &blocked)]);
    let remaining = h.state_of(&h.repo_a).await.attempts;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].scope_id, live);
    assert_eq!(h.route_count().await, 1);
}

#[tokio::test]
async fn a_start_that_commits_after_its_attempt_was_swept_is_denied_and_abandoned() {
    let h = Harness::new();
    let resolver = async |dir: &str| resolve_git_dir(Path::new(dir)).await;
    let model_state = async |_: &Path, _: &ClaudeModelEvidence| Ok(None);
    let operations = Mutex::new(Vec::new());
    let seam = async |root: &Path, payload: &str, _: Option<&RecordingLogger>| {
        let parsed: Value = serde_json::from_str(payload).expect("seam payload is JSON");
        let operation = parsed["operation"].as_str().expect("operation").to_string();
        let scope_id = parsed["scope_id"].as_str().expect("scope").to_string();
        if operation == "start" {
            state::remove_attempt(&root.join(".git"), &scope_id).await?;
        }
        operations.lock().unwrap().push((operation, scope_id));
        Ok(String::new())
    };

    let response = run_claude_mutation_scope_from_payload_with_resolver(
        &pre(None, "t1", &h.repo_a).to_string(),
        Some(&h.logger),
        h.repo_a.to_str(),
        &resolver,
        &model_state,
        &seam,
    )
    .await
    .unwrap();

    assert!(is_deny(&response));
    let operations = operations.into_inner().unwrap();
    let [(start, started), (abandon, abandoned)] = &operations[..] else {
        panic!("expected start then abandon, got {operations:?}");
    };
    assert_eq!((start.as_str(), abandon.as_str()), ("start", "abandon"));
    assert_eq!(started, abandoned);
}
