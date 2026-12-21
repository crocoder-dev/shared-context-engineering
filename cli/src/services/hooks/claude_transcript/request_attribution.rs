use std::collections::{BTreeSet, HashMap, HashSet};

use super::ClaudeUsageRecordOrigin;
use super::{non_empty, record_timestamp_ms, ClaudeTranscriptUsageSnapshot, UsageTranscriptRecord};

pub const CLAUDE_TURN_WALK_MAX_STEPS: usize = 10_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WalkError {
    MissingParent,
    Cycle,
    ChainRoot,
    BoundExceeded,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaudeTranscriptRequest {
    pub agent_id: Option<String>,
    pub origin: ClaudeUsageRecordOrigin,
    pub message_id: String,
    pub api_request_id: Option<String>,
    pub provider_request_id: Option<String>,
    pub started_at_ms: Option<i64>,
    pub attribution: Result<BTreeSet<String>, WalkError>,
}

pub(super) type TurnWalkMemo<'a> = HashMap<&'a str, (&'a str, usize)>;

struct ChainNode {
    parent_uuid: Option<String>,
    turn_prompt_id: Option<String>,
    sidechain_prompt_id: Option<String>,
}

#[derive(Default)]
pub(super) struct TranscriptChainIndex {
    nodes: HashMap<String, ChainNode>,
    api_request_started_at_ms: HashMap<String, i64>,
}

impl TranscriptChainIndex {
    pub(super) fn observe(&mut self, record: &UsageTranscriptRecord) {
        let record_type = record.record_type.as_deref();
        if record_type == Some("api-request") {
            if let (Some(id), Some(started_at_ms)) = (
                non_empty(record.id.clone()),
                record.timestamp.as_ref().and_then(record_timestamp_ms),
            ) {
                self.api_request_started_at_ms
                    .entry(id)
                    .or_insert(started_at_ms);
            }
        }
        let Some(uuid) = non_empty(record.uuid.clone()) else {
            return;
        };
        let turn_prompt_id = if record_type == Some("user") {
            non_empty(record.turn_prompt_id.clone())
        } else {
            None
        };
        let sidechain_prompt_id = if record.is_sidechain == Some(true) {
            non_empty(record.prompt_id.clone())
        } else {
            None
        };
        self.nodes.insert(
            uuid,
            ChainNode {
                parent_uuid: non_empty(record.parent_uuid.clone()),
                turn_prompt_id,
                sidechain_prompt_id,
            },
        );
    }

    pub(super) fn resolve_turn<'a>(
        &'a self,
        parent_uuid: Option<&str>,
        memo: &mut TurnWalkMemo<'a>,
        max_steps: usize,
    ) -> Result<String, WalkError> {
        let mut visited = HashSet::new();
        let mut path: Vec<&'a str> = Vec::new();
        let mut root: Option<&'a ChainNode> = None;
        let mut cursor = parent_uuid;
        let (prompt_id, distance_past_path) = loop {
            let Some(uuid) = cursor else {
                let prompt_id = root
                    .and_then(|root| root.sidechain_prompt_id.as_deref())
                    .ok_or(WalkError::ChainRoot)?;
                break (prompt_id, 0);
            };
            if path.len() == max_steps {
                return Err(WalkError::BoundExceeded);
            }
            if let Some(&(prompt_id, distance)) = memo.get(uuid) {
                if path.len() + distance > max_steps {
                    return Err(WalkError::BoundExceeded);
                }
                break (prompt_id, distance);
            }
            if !visited.insert(uuid) {
                return Err(WalkError::Cycle);
            }
            let (key, node) = self
                .nodes
                .get_key_value(uuid)
                .ok_or(WalkError::MissingParent)?;
            path.push(key);
            if let Some(prompt_id) = node.turn_prompt_id.as_deref() {
                break (prompt_id, 0);
            }
            root = Some(node);
            cursor = node.parent_uuid.as_deref();
        };
        let path_len = path.len();
        for (position, uuid) in path.into_iter().enumerate() {
            memo.insert(uuid, (prompt_id, path_len - position + distance_past_path));
        }
        Ok(prompt_id.to_owned())
    }

    #[cfg(test)]
    pub(super) fn resolve_turn_unmemoized(
        &self,
        parent_uuid: Option<&str>,
        max_steps: usize,
    ) -> Result<String, WalkError> {
        let mut visited = HashSet::new();
        let mut root: Option<&ChainNode> = None;
        let mut cursor = parent_uuid;
        while let Some(uuid) = cursor {
            if visited.len() == max_steps {
                return Err(WalkError::BoundExceeded);
            }
            if !visited.insert(uuid) {
                return Err(WalkError::Cycle);
            }
            let node = self.nodes.get(uuid).ok_or(WalkError::MissingParent)?;
            if let Some(prompt_id) = &node.turn_prompt_id {
                return Ok(prompt_id.clone());
            }
            root = Some(node);
            cursor = node.parent_uuid.as_deref();
        }
        root.and_then(|root| root.sidechain_prompt_id.clone())
            .ok_or(WalkError::ChainRoot)
    }
}

pub(super) struct PendingRequest {
    first_seen: usize,
    agent_id: Option<String>,
    origin: ClaudeUsageRecordOrigin,
    message_id: String,
    api_request_id: Option<String>,
    provider_request_id: Option<String>,
    record_parents: Vec<Option<String>>,
}

pub(super) fn record_request(
    pending_requests: &mut HashMap<String, PendingRequest>,
    snapshot: &ClaudeTranscriptUsageSnapshot,
    parent_uuid: Option<String>,
    request_ref: Option<String>,
) {
    let message_id = &snapshot.snapshot.message_id;
    let first_seen = pending_requests.len();
    let pending = pending_requests
        .entry(message_id.clone())
        .or_insert_with(|| PendingRequest {
            first_seen,
            agent_id: snapshot.agent_id.clone(),
            origin: snapshot.origin.clone(),
            message_id: message_id.clone(),
            api_request_id: None,
            provider_request_id: None,
            record_parents: Vec::new(),
        });
    if pending.api_request_id.is_none() {
        pending.api_request_id = request_ref;
    }
    if pending.provider_request_id.is_none() {
        pending
            .provider_request_id
            .clone_from(&snapshot.snapshot.request_id);
    }
    pending.record_parents.push(parent_uuid);
}

pub(super) fn resolve_requests(
    pending_requests: HashMap<String, PendingRequest>,
    index: &TranscriptChainIndex,
) -> Vec<ClaudeTranscriptRequest> {
    let mut memo = TurnWalkMemo::new();
    let mut pending_requests: Vec<PendingRequest> = pending_requests.into_values().collect();
    pending_requests.sort_unstable_by_key(|pending| pending.first_seen);
    pending_requests
        .into_iter()
        .map(|pending| {
            let started_at_ms = pending
                .api_request_id
                .as_ref()
                .and_then(|id| index.api_request_started_at_ms.get(id).copied());
            let attribution = pending
                .record_parents
                .iter()
                .map(|parent| {
                    index.resolve_turn(parent.as_deref(), &mut memo, CLAUDE_TURN_WALK_MAX_STEPS)
                })
                .collect();
            ClaudeTranscriptRequest {
                agent_id: pending.agent_id,
                origin: pending.origin,
                message_id: pending.message_id,
                api_request_id: pending.api_request_id,
                provider_request_id: pending.provider_request_id,
                started_at_ms,
                attribution,
            }
        })
        .collect()
}
