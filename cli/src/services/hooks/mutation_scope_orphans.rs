use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};

use crate::services::agent_trace_db::repository::{
    ExistingRepositoryDbError, RepositoryAgentTraceDb,
};
use crate::services::agent_trace_storage::{
    resolve_existing_agent_trace_storage_for_maintenance, AgentTraceStorageContext,
};
use crate::services::config;
use crate::services::mutation_trace::runtime::{resolve_git_dir, resolve_worktree_id};
use crate::services::mutation_trace::store::MutationTraceStore;
use crate::services::mutation_trace::types::{ActorKind, ScopeId};

use super::mutation_scope_owner::is_definitely_dead;
use super::{
    claude_mutation_scope, codex_mutation_scope, opencode_mutation_scope, pi_mutation_scope,
};

const STALE_WARNING_AGE: Duration = Duration::from_hours(1);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OrphanedMutationScope {
    pub(crate) scope_id: ScopeId,
    pub(crate) actor_kind: ActorKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StaleMutationScope {
    pub(crate) scope_id: ScopeId,
    pub(crate) actor_kind: ActorKind,
    pub(crate) reason: StaleReason,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StaleReason {
    HarnessExited,
    OpenForOverAnHour,
}

#[derive(Debug)]
pub(crate) struct UnreadableAdapterState {
    pub(crate) actor_kind: ActorKind,
    pub(crate) active_scopes: usize,
    pub(crate) error: anyhow::Error,
}

#[derive(Debug, Default)]
pub(crate) struct ActiveScopes {
    pub(crate) orphaned: Vec<OrphanedMutationScope>,
    pub(crate) unreadable: Vec<UnreadableAdapterState>,
    tracked: Vec<TrackedScope>,
}

#[derive(Debug)]
struct TrackedScope {
    scope_id: ScopeId,
    actor_kind: ActorKind,
    harness_exited: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ActiveScopeInspection {
    pub(crate) orphaned: Vec<OrphanedMutationScope>,
    pub(crate) stale: Vec<StaleMutationScope>,
    pub(crate) unreadable: Vec<UnreadableAdapterState>,
}

pub(crate) async fn inspect_active_scopes(repository_root: &Path) -> Result<ActiveScopeInspection> {
    let storage_config = config::resolve_agent_trace_storage_runtime_config(repository_root)
        .context("Failed to resolve Agent Trace repository storage config.")?;
    let opened = resolve_existing_agent_trace_storage_for_maintenance(&AgentTraceStorageContext {
        repository_root,
        explicit_repository_id: storage_config.repository_id.as_deref(),
        repository_remote: &storage_config.repository_remote,
    })
    .await;
    let mut storage = match opened {
        Ok(storage) => storage,
        Err(error)
            if matches!(
                error.downcast_ref(),
                Some(ExistingRepositoryDbError::Missing { .. })
            ) =>
        {
            return Ok(ActiveScopeInspection::default());
        }
        Err(error) => return Err(error),
    };
    inspect_active_scopes_in(repository_root, &mut storage.db).await
}

async fn inspect_active_scopes_in(
    repository_root: &Path,
    db: &mut RepositoryAgentTraceDb,
) -> Result<ActiveScopeInspection> {
    let active = classify_active_scopes(repository_root, db).await?;
    let worktree = resolve_worktree_id(repository_root).await?;
    let long_open = MutationTraceStore::new(db)
        .load_active_scope_ids_opened_before(&worktree, SystemTime::now() - STALE_WARNING_AGE)
        .await?;
    let stale = active
        .tracked
        .into_iter()
        .filter_map(|scope| {
            let reason = if scope.harness_exited {
                StaleReason::HarnessExited
            } else if long_open.contains(&scope.scope_id) {
                StaleReason::OpenForOverAnHour
            } else {
                return None;
            };
            Some(StaleMutationScope {
                scope_id: scope.scope_id,
                actor_kind: scope.actor_kind,
                reason,
            })
        })
        .collect();
    Ok(ActiveScopeInspection {
        orphaned: active.orphaned,
        stale,
        unreadable: active.unreadable,
    })
}

pub(crate) async fn classify_active_scopes(
    repository_root: &Path,
    db: &mut RepositoryAgentTraceDb,
) -> Result<ActiveScopes> {
    let git_dir = resolve_git_dir(repository_root).await?;
    let worktree = resolve_worktree_id(repository_root).await?;
    let active = MutationTraceStore::new(db)
        .load_active_scopes(&worktree)
        .await?;

    let mut result = ActiveScopes::default();
    for actor_kind in [
        ActorKind::ClaudeCode,
        ActorKind::Codex,
        ActorKind::OpenCode,
        ActorKind::Pi,
    ] {
        let candidates: Vec<ScopeId> = active
            .iter()
            .filter(|(scope_id, scope)| {
                scope.actor_kind == actor_kind && adapter_of(scope_id) == Some(actor_kind)
            })
            .map(|(scope_id, _)| scope_id.clone())
            .collect();
        if candidates.is_empty() {
            continue;
        }
        let tracked = match tracked_scopes(actor_kind, &git_dir).await {
            Ok(tracked) => tracked,
            Err(error) => {
                result.unreadable.push(UnreadableAdapterState {
                    actor_kind,
                    active_scopes: candidates.len(),
                    error,
                });
                continue;
            }
        };
        for scope_id in candidates {
            match tracked.get(&scope_id.0) {
                Some(&harness_exited) => result.tracked.push(TrackedScope {
                    scope_id,
                    actor_kind,
                    harness_exited,
                }),
                None => result.orphaned.push(OrphanedMutationScope {
                    scope_id,
                    actor_kind,
                }),
            }
        }
    }
    Ok(result)
}

fn adapter_of(scope_id: &ScopeId) -> Option<ActorKind> {
    let (scheme, _) = scope_id.0.split_once('|')?;
    match scheme {
        claude_mutation_scope::CLAUDE_SCOPE_ID_SCHEME => Some(ActorKind::ClaudeCode),
        codex_mutation_scope::CODEX_SCOPE_ID_SCHEME => Some(ActorKind::Codex),
        opencode_mutation_scope::OPENCODE_SCOPE_ID_SCHEME => Some(ActorKind::OpenCode),
        pi_mutation_scope::PI_SCOPE_ID_SCHEME => Some(ActorKind::Pi),
        _ => None,
    }
}

pub(crate) async fn forget_abandoned_attempt(
    repository_root: &Path,
    scope_id: &ScopeId,
) -> Result<()> {
    let Some(actor_kind) = adapter_of(scope_id) else {
        return Ok(());
    };
    let git_dir = resolve_git_dir(repository_root).await?;
    match actor_kind {
        ActorKind::ClaudeCode => {
            claude_mutation_scope::state::remove_attempt(&git_dir, &scope_id.0).await
        }
        ActorKind::Codex => {
            codex_mutation_scope::state::remove_attempt(&git_dir, &scope_id.0).await
        }
        ActorKind::OpenCode => {
            opencode_mutation_scope::state::remove_attempt(&git_dir, &scope_id.0).await
        }
        ActorKind::Pi => pi_mutation_scope::state::remove_attempt(&git_dir, &scope_id.0).await,
    }
}

async fn tracked_scopes(actor_kind: ActorKind, git_dir: &Path) -> Result<BTreeMap<String, bool>> {
    Ok(match actor_kind {
        ActorKind::ClaudeCode => claude_mutation_scope::state::read_state(git_dir)
            .await?
            .attempts
            .into_iter()
            .map(|attempt| (attempt.scope_id, false))
            .collect(),
        ActorKind::Codex => codex_mutation_scope::state::read_state(git_dir)
            .await?
            .attempts
            .into_iter()
            .map(|attempt| (attempt.scope_id, false))
            .collect(),
        ActorKind::OpenCode => opencode_mutation_scope::state::read_state(git_dir)
            .await?
            .attempts
            .into_iter()
            .map(|attempt| {
                let harness_exited = attempt.phase
                    == opencode_mutation_scope::state::AttemptPhase::Active
                    && attempt.owner.as_ref().is_some_and(is_definitely_dead);
                (attempt.scope_id, harness_exited)
            })
            .collect(),
        ActorKind::Pi => pi_mutation_scope::state::read_state(git_dir)
            .await?
            .attempts
            .into_iter()
            .map(|attempt| {
                let harness_exited = attempt.phase
                    != pi_mutation_scope::state::AttemptPhase::PendingAbandon
                    && is_definitely_dead(&attempt.owner);
                (attempt.scope_id, harness_exited)
            })
            .collect(),
    })
}

#[cfg(test)]
#[path = "mutation_scope_orphans/tests.rs"]
mod tests;
