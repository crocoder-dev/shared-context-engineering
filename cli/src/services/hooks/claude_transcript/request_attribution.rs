use std::collections::{BTreeSet, HashMap, HashSet};

use super::ClaudeUsageRecordOrigin;
use super::{non_empty, record_timestamp_ms, ClaudeTranscriptUsageSnapshot, UsageTranscriptRecord};

pub const CLAUDE_TURN_WALK_MAX_STEPS: usize = 10_000;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ClaudeTurnWalkEnd {
    MissingParent,
    Cycle,
    ChainRoot,
    BoundExceeded,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClaudeTurnAttribution {
    Attributed(BTreeSet<String>),
    Unattributed(BTreeSet<ClaudeTurnWalkEnd>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaudeTranscriptRequest {
    pub agent_id: Option<String>,
    pub origin: ClaudeUsageRecordOrigin,
    pub message_id: String,
    pub api_request_id: Option<String>,
    pub provider_request_id: Option<String>,
    pub started_at_ms: Option<i64>,
    pub attribution: ClaudeTurnAttribution,
}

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

    fn resolve_turn(&self, parent_uuid: Option<&str>) -> Result<String, ClaudeTurnWalkEnd> {
        let mut visited = HashSet::new();
        let mut root: Option<&ChainNode> = None;
        let mut cursor = parent_uuid;
        while let Some(uuid) = cursor {
            if visited.len() == CLAUDE_TURN_WALK_MAX_STEPS {
                return Err(ClaudeTurnWalkEnd::BoundExceeded);
            }
            if !visited.insert(uuid) {
                return Err(ClaudeTurnWalkEnd::Cycle);
            }
            let node = self
                .nodes
                .get(uuid)
                .ok_or(ClaudeTurnWalkEnd::MissingParent)?;
            if let Some(prompt_id) = &node.turn_prompt_id {
                return Ok(prompt_id.clone());
            }
            root = Some(node);
            cursor = node.parent_uuid.as_deref();
        }
        root.and_then(|root| root.sidechain_prompt_id.clone())
            .ok_or(ClaudeTurnWalkEnd::ChainRoot)
    }
}

pub(super) struct RequestRecordLinks {
    pub(super) parent_uuid: Option<String>,
    pub(super) request_ref: Option<String>,
}

impl RequestRecordLinks {
    pub(super) fn of(record: &UsageTranscriptRecord) -> Self {
        Self {
            parent_uuid: non_empty(record.parent_uuid.clone()),
            request_ref: non_empty(record.request_ref.clone()),
        }
    }
}

struct PendingRequest {
    agent_id: Option<String>,
    origin: ClaudeUsageRecordOrigin,
    message_id: String,
    api_request_id: Option<String>,
    provider_request_id: Option<String>,
    record_parents: Vec<Option<String>>,
}

#[derive(Default)]
pub(super) struct RequestCollector {
    pending: Vec<PendingRequest>,
    by_message_id: HashMap<String, usize>,
}

impl RequestCollector {
    pub(super) fn record(
        &mut self,
        snapshot: &ClaudeTranscriptUsageSnapshot,
        links: RequestRecordLinks,
    ) {
        let message_id = &snapshot.snapshot.message_id;
        let position = *self
            .by_message_id
            .entry(message_id.clone())
            .or_insert_with(|| {
                self.pending.push(PendingRequest {
                    agent_id: snapshot.agent_id.clone(),
                    origin: snapshot.origin.clone(),
                    message_id: message_id.clone(),
                    api_request_id: None,
                    provider_request_id: None,
                    record_parents: Vec::new(),
                });
                self.pending.len() - 1
            });
        let pending = &mut self.pending[position];
        if pending.api_request_id.is_none() {
            pending.api_request_id = links.request_ref;
        }
        if pending.provider_request_id.is_none() {
            pending
                .provider_request_id
                .clone_from(&snapshot.snapshot.request_id);
        }
        pending.record_parents.push(links.parent_uuid);
    }

    pub(super) fn resolve(self, index: &TranscriptChainIndex) -> Vec<ClaudeTranscriptRequest> {
        self.pending
            .into_iter()
            .map(|pending| {
                let started_at_ms = pending
                    .api_request_id
                    .as_ref()
                    .and_then(|id| index.api_request_started_at_ms.get(id).copied());
                let attribution = message_attribution(
                    pending
                        .record_parents
                        .iter()
                        .map(|parent| index.resolve_turn(parent.as_deref())),
                );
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
}

fn message_attribution(
    record_turns: impl Iterator<Item = Result<String, ClaudeTurnWalkEnd>>,
) -> ClaudeTurnAttribution {
    let mut prompts = BTreeSet::new();
    let mut ends = BTreeSet::new();
    for turn in record_turns {
        match turn {
            Ok(prompt_id) => {
                prompts.insert(prompt_id);
            }
            Err(end) => {
                ends.insert(end);
            }
        }
    }
    if ends.is_empty() {
        ClaudeTurnAttribution::Attributed(prompts)
    } else {
        ClaudeTurnAttribution::Unattributed(ends)
    }
}
