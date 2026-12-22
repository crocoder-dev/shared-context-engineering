use std::collections::BTreeSet;
use std::path::Path;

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OrphanedMutationScope {
    pub(crate) scope_id: ScopeId,
    pub(crate) actor_kind: ActorKind,
}

/// Inspects the existing repository DB without creating or migrating it.
pub(crate) async fn inspect_orphaned_scopes(
    repository_root: &Path,
) -> Result<Vec<OrphanedMutationScope>> {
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
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    find_orphaned_scopes(repository_root, &mut storage.db).await
}

/// Finds scopes that are active in the trace DB but that no live execution can still close.
///
/// Adapters persist an attempt before its scope starts and remove it only after the scope is
/// terminal. The DB must therefore be read before adapter state: a scope that was active in the
/// first read and is untracked in the second has either lost its attempt or already terminated,
/// and abandoning a terminal scope changes nothing.
pub(crate) async fn find_orphaned_scopes(
    repository_root: &Path,
    db: &mut RepositoryAgentTraceDb,
) -> Result<Vec<OrphanedMutationScope>> {
    let git_dir = resolve_git_dir(repository_root).await?;
    let worktree = resolve_worktree_id(repository_root).await?;
    let active = MutationTraceStore::new(db)
        .load_active_scopes(&worktree)
        .await?;

    let mut orphans = Vec::new();
    for actor_kind in [
        ActorKind::ClaudeCode,
        ActorKind::Codex,
        ActorKind::OpenCode,
        ActorKind::Pi,
    ] {
        let candidates: Vec<ScopeId> = active
            .iter()
            .filter(|(scope_id, scope)| {
                scope.actor_kind == actor_kind && is_adapter_scope(actor_kind, scope_id)
            })
            .map(|(scope_id, _)| scope_id.clone())
            .collect();
        if candidates.is_empty() {
            continue;
        }
        // Unreadable adapter state proves nothing about liveness, so its scopes are left alone.
        let Ok(tracked) = possibly_live_scope_ids(actor_kind, &git_dir).await else {
            continue;
        };
        orphans.extend(
            candidates
                .into_iter()
                .filter(|scope_id| !tracked.contains(&scope_id.0))
                .map(|scope_id| OrphanedMutationScope {
                    scope_id,
                    actor_kind,
                }),
        );
    }
    Ok(orphans)
}

/// Scopes opened through the generic ingress have no adapter state to compare against.
fn is_adapter_scope(actor_kind: ActorKind, scope_id: &ScopeId) -> bool {
    let scheme = match actor_kind {
        ActorKind::ClaudeCode => claude_mutation_scope::CLAUDE_SCOPE_ID_SCHEME,
        ActorKind::Codex => codex_mutation_scope::CODEX_SCOPE_ID_SCHEME,
        ActorKind::OpenCode => opencode_mutation_scope::OPENCODE_SCOPE_ID_SCHEME,
        ActorKind::Pi => pi_mutation_scope::PI_SCOPE_ID_SCHEME,
    };
    scope_id
        .0
        .strip_prefix(scheme)
        .is_some_and(|rest| rest.starts_with('|'))
}

async fn possibly_live_scope_ids(
    actor_kind: ActorKind,
    git_dir: &Path,
) -> Result<BTreeSet<String>> {
    Ok(match actor_kind {
        ActorKind::ClaudeCode => claude_mutation_scope::state::read_state(git_dir)
            .await?
            .attempts
            .into_iter()
            .map(|attempt| attempt.scope_id)
            .collect(),
        ActorKind::Codex => codex_mutation_scope::state::read_state(git_dir)
            .await?
            .attempts
            .into_iter()
            .map(|attempt| attempt.scope_id)
            .collect(),
        ActorKind::OpenCode => opencode_mutation_scope::state::read_state(git_dir)
            .await?
            .attempts
            .into_iter()
            .filter(|attempt| !attempt.owner.as_ref().is_some_and(is_definitely_dead))
            .map(|attempt| attempt.scope_id)
            .collect(),
        ActorKind::Pi => pi_mutation_scope::state::read_state(git_dir)
            .await?
            .attempts
            .into_iter()
            .filter(|attempt| !is_definitely_dead(&attempt.owner))
            .map(|attempt| attempt.scope_id)
            .collect(),
    })
}

#[cfg(test)]
#[path = "mutation_scope_orphans/tests.rs"]
mod tests;
