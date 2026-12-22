use std::path::{Path, PathBuf};

use serde_json::json;

use super::{
    classify_active_scopes, inspect_active_scopes_in, OrphanedMutationScope, StaleMutationScope,
    StaleReason,
};
use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::hooks::mutation_scope::run_mutation_scope_from_payload_with;
use crate::services::hooks::mutation_scope_owner::process_owner_for;
use crate::services::hooks::{
    claude_mutation_scope, codex_mutation_scope, opencode_mutation_scope, pi_mutation_scope,
};
use crate::services::mutation_trace::types::{ActorKind, ScopeId};
use crate::services::observability::traits::NoopLogger;

struct Repo {
    _root: tempfile::TempDir,
    work: PathBuf,
    git_dir: PathBuf,
    db_path: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let work = root.path().canonicalize().expect("canonical").join("work");
        std::fs::create_dir_all(&work).expect("mkdir");
        git(&work, &["init", "--quiet"]);
        git(&work, &["config", "user.name", "SCE Test"]);
        git(&work, &["config", "user.email", "t@example.invalid"]);
        git(&work, &["config", "commit.gpgsign", "false"]);
        git(&work, &["commit", "--allow-empty", "-q", "-m", "init"]);
        Self {
            git_dir: work.join(".git"),
            db_path: root.path().join("agent-trace.db"),
            work,
            _root: root,
        }
    }

    async fn db(&self) -> RepositoryAgentTraceDb {
        RepositoryAgentTraceDb::new_at(&self.db_path)
            .await
            .expect("open db")
    }

    async fn drive(&self, payload: serde_json::Value) {
        run_mutation_scope_from_payload_with(
            &self.work,
            &payload.to_string(),
            None::<&NoopLogger>,
            async |_: &Path, _: &'static str| RepositoryAgentTraceDb::new_at(&self.db_path).await,
            &mut std::io::sink(),
        )
        .await
        .expect("boundary completes");
    }

    async fn start(&self, scope_id: &str, actor_kind: &str) {
        self.drive(json!({
            "operation": "start",
            "scope_id": scope_id,
            "event_id": format!("{scope_id}|start"),
            "actor_kind": actor_kind,
        }))
        .await;
    }

    async fn orphans(&self) -> Vec<OrphanedMutationScope> {
        classify_active_scopes(&self.work, &mut self.db().await)
            .await
            .expect("scopes load")
            .orphaned
    }

    async fn stale(&self) -> Vec<StaleMutationScope> {
        inspect_active_scopes_in(&self.work, &mut self.db().await)
            .await
            .expect("scopes load")
            .stale
    }

    async fn backdate(&self, scope_id: &str, created_at: &str) {
        self.db()
            .await
            .execute(
                "UPDATE mutation_trace_scopes SET created_at = ?1 WHERE scope_id = ?2",
                (created_at, scope_id),
            )
            .await
            .expect("backdate");
    }

    async fn status(&self, scope_id: &str) -> String {
        self.db()
            .await
            .query_map(
                "SELECT status FROM mutation_trace_scopes WHERE scope_id = ?1",
                (scope_id,),
                |row| Ok(row.get::<String>(0)?),
            )
            .await
            .expect("status loads")
            .pop()
            .expect("scope exists")
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

fn orphan(scope_id: &str, actor_kind: ActorKind) -> OrphanedMutationScope {
    OrphanedMutationScope {
        scope_id: ScopeId(scope_id.to_owned()),
        actor_kind,
    }
}

const ADAPTER_SCOPES: [(&str, &str, ActorKind); 4] = [
    ("cc-tool-v1|n=1|lost", "claude_code", ActorKind::ClaudeCode),
    ("cx-tool-v1|n=1|lost", "codex", ActorKind::Codex),
    ("oc-tool-v1|lost", "opencode", ActorKind::OpenCode),
    ("pi-tool-v1|n=1|lost", "pi", ActorKind::Pi),
];

#[tokio::test]
async fn untracked_scope_is_an_orphan_for_every_harness_and_the_next_start_abandons_it() {
    for (scope_id, actor, actor_kind) in ADAPTER_SCOPES {
        let repo = Repo::new();
        repo.start(scope_id, actor).await;
        assert_eq!(repo.orphans().await, vec![orphan(scope_id, actor_kind)]);

        repo.start("external|unrelated", "codex").await;

        assert_eq!(repo.status(scope_id).await, "abandoned", "{actor}");
        assert_eq!(repo.status("external|unrelated").await, "active");
        assert!(repo.orphans().await.is_empty());
    }
}

#[tokio::test]
async fn scopes_tracked_by_their_adapter_are_never_orphans() {
    let repo = Repo::new();
    let claude = track(&repo, ActorKind::ClaudeCode).await;
    repo.start(&claude, "claude_code").await;

    assert!(repo.orphans().await.is_empty());
    repo.start("external|unrelated", "codex").await;
    assert_eq!(repo.status(&claude).await, "active");
}

#[tokio::test]
async fn unreadable_adapter_state_protects_only_that_adapters_scopes() {
    let repo = Repo::new();
    let state_paths = [
        claude_mutation_scope::state::state_path(&repo.git_dir),
        codex_mutation_scope::state::state_path(&repo.git_dir),
        opencode_mutation_scope::state::state_path(&repo.git_dir),
        pi_mutation_scope::state::state_path(&repo.git_dir),
    ];
    std::fs::create_dir_all(repo.git_dir.join("sce")).expect("mkdir");
    for path in &state_paths {
        std::fs::write(path, "not json").expect("write");
    }
    for (scope_id, actor, _) in ADAPTER_SCOPES {
        repo.start(scope_id, actor).await;
    }
    let active = classify_active_scopes(&repo.work, &mut repo.db().await)
        .await
        .expect("scopes load");
    assert!(active.orphaned.is_empty());
    assert_eq!(
        active
            .unreadable
            .iter()
            .map(|adapter| (adapter.actor_kind, adapter.active_scopes))
            .collect::<Vec<_>>(),
        ADAPTER_SCOPES.map(|(_, _, actor_kind)| (actor_kind, 1))
    );

    std::fs::remove_file(&state_paths[0]).expect("remove");
    assert_eq!(
        repo.orphans().await,
        vec![orphan("cc-tool-v1|n=1|lost", ActorKind::ClaudeCode)]
    );
}

async fn track(repo: &Repo, actor_kind: ActorKind) -> String {
    let git_dir = &repo.git_dir;
    match actor_kind {
        ActorKind::ClaudeCode => {
            claude_mutation_scope::state::allocate_attempt(
                git_dir,
                &claude_mutation_scope::AttemptKey {
                    session_id: "tracked".into(),
                    agent_id: None,
                    tool_use_id: "t1".into(),
                },
                "Bash",
            )
            .await
            .expect("allocate")
            .attempt
            .scope_id
        }
        ActorKind::Codex => {
            let decision = codex_mutation_scope::state::admit_tracked_attempt(
                git_dir,
                &codex_mutation_scope::AttemptKey {
                    session_id: "tracked".into(),
                    agent_id: None,
                    tool_use_id: "t1".into(),
                },
                "turn",
                "Bash",
            )
            .await
            .expect("admission");
            let codex_mutation_scope::state::AdmitDecision::Admitted(admitted) = decision else {
                panic!("expected admission, got {decision:?}");
            };
            admitted.attempt.scope_id
        }
        ActorKind::OpenCode => {
            let decision = opencode_mutation_scope::state::admit_tracked_attempt(
                git_dir,
                &opencode_mutation_scope::AttemptKey {
                    session_id: "tracked".into(),
                    call_id: "c1".into(),
                },
                "bash",
            )
            .await
            .expect("admission");
            let opencode_mutation_scope::state::AdmitDecision::Admitted(admitted) = decision else {
                panic!("expected admission, got {decision:?}");
            };
            let scope_id = admitted.attempt.scope_id;
            opencode_mutation_scope::state::mark_active(git_dir, &scope_id)
                .await
                .expect("mark active");
            scope_id
        }
        ActorKind::Pi => {
            let decision = pi_mutation_scope::state::admit_tracked_attempt(
                git_dir,
                &pi_mutation_scope::AttemptKey {
                    session_id: "tracked".into(),
                    tool_call_id: "c1".into(),
                },
                "bash",
            )
            .await
            .expect("admission");
            let pi_mutation_scope::state::AdmitDecision::Admitted(admitted) = decision else {
                panic!("expected admission, got {decision:?}");
            };
            admitted.attempt.scope_id
        }
    }
}

fn kill_recorded_owner(state_path: &Path) {
    let mut child = std::process::Command::new("true").spawn().expect("spawn");
    let dead = process_owner_for(i32::try_from(child.id()).expect("pid"));
    child.wait().expect("reap");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state_path).expect("read")).expect("json");
    state["attempts"][0]["owner"] = serde_json::to_value(dead).expect("owner");
    std::fs::write(state_path, state.to_string()).expect("write");
}

#[tokio::test]
async fn a_tracked_scope_whose_harness_exited_is_stale_and_survives_the_next_start() {
    for (actor, actor_kind) in [("opencode", ActorKind::OpenCode), ("pi", ActorKind::Pi)] {
        let repo = Repo::new();
        let scope_id = track(&repo, actor_kind).await;
        repo.start(&scope_id, actor).await;
        assert!(repo.stale().await.is_empty(), "{actor}");

        kill_recorded_owner(&match actor_kind {
            ActorKind::Pi => pi_mutation_scope::state::state_path(&repo.git_dir),
            _ => opencode_mutation_scope::state::state_path(&repo.git_dir),
        });

        assert!(repo.orphans().await.is_empty(), "{actor}");
        assert_eq!(
            repo.stale().await,
            vec![StaleMutationScope {
                scope_id: ScopeId(scope_id.clone()),
                actor_kind,
                reason: StaleReason::HarnessExited,
            }]
        );
        repo.start("external|unrelated", "codex").await;
        assert_eq!(repo.status(&scope_id).await, "active", "{actor}");
    }
}

#[tokio::test]
async fn a_long_open_tracked_scope_is_stale_for_every_harness_and_never_expires() {
    for (_, actor, actor_kind) in ADAPTER_SCOPES {
        let repo = Repo::new();
        let scope_id = track(&repo, actor_kind).await;
        repo.start(&scope_id, actor).await;
        assert!(repo.stale().await.is_empty(), "{actor}");

        repo.backdate(&scope_id, "2020-01-01T00:00:00.000Z").await;

        assert_eq!(
            repo.stale().await,
            vec![StaleMutationScope {
                scope_id: ScopeId(scope_id.clone()),
                actor_kind,
                reason: StaleReason::OpenForOverAnHour,
            }]
        );
        repo.start("external|unrelated", "codex").await;
        assert_eq!(repo.status(&scope_id).await, "active", "{actor}");
    }
}

#[tokio::test]
async fn abandon_completes_when_an_interrupted_boundary_left_its_fence_armed() {
    let repo = Repo::new();
    repo.start("external|rejected", "codex").await;
    std::fs::write(repo.git_dir.join("sce/mutation-cursor-tainted"), "").expect("arm fence");

    repo.drive(json!({ "operation": "abandon", "scope_id": "external|rejected" }))
        .await;

    assert_eq!(repo.status("external|rejected").await, "abandoned");
}
