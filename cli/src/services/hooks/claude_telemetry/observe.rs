//! Pure observation core.
//!
//! Applies one parsed hook event and its transcript reads to the per-session
//! state and returns the OTLP requests to send. It performs no authorization
//! and no network access; the caller owns both.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::Path;

use chrono::DateTime;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;

use crate::services::hooks::claude_model_resolver::claude_subagent_transcript_path;

use super::otlp::{
    build_metrics_request, build_trace_request, chat_attributes, chat_span_id, subagent_attributes,
    subagent_span_id, tool_attributes, tool_span_id, trace_id, turn_attributes, turn_span_id,
    Identity, MetricWindow, SpanOutcome, SpanSpec, ToolAttributes,
};
use super::pricing::{estimate_costs, BillingMode};
use super::state::{
    Checkpoint, LoadedState, OpenTurn, SessionHandle, SessionState, StateError, StateStore,
    SubagentEntry, ToolEntry, OPEN_SUBAGENTS_CAP, OPEN_TOOLS_CAP, STOPPED_SUBAGENT_DRAINS,
};
use super::usage::{read_subagent_usage_window, read_usage_window, UsageReadError, UsageWindow};

#[derive(Debug)]
pub enum ObserveError {
    State(StateError),
    Transcript(UsageReadError),
}

impl fmt::Display for ObserveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::State(error) => write!(f, "{error}"),
            Self::Transcript(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ObserveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::State(error) => Some(error),
            Self::Transcript(error) => Some(error),
        }
    }
}

impl From<StateError> for ObserveError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

impl From<UsageReadError> for ObserveError {
    fn from(error: UsageReadError) -> Self {
        Self::Transcript(error)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    pub session_id: &'a str,
    pub transcript_path: &'a Path,
    pub repository_id: &'a str,
    pub fingerprint: &'a str,
    pub billing_mode: BillingMode,
    pub now_ns: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolStart {
    pub tool_use_id: String,
    pub tool_name: String,
    pub agent_id: Option<String>,
    pub skill_name: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolEnd {
    pub tool_use_id: String,
    pub tool_name: String,
    pub agent_id: Option<String>,
    pub failed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HookEvent {
    UserPromptSubmit,
    ToolStart(ToolStart),
    ToolEnd(ToolEnd),
    SubagentStart {
        agent_id: String,
        agent_type: String,
    },
    SubagentStop {
        agent_id: String,
    },
    Stop,
    StopFailure,
    SessionEnd,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Observation {
    pub traces: Option<ExportTraceServiceRequest>,
    pub metrics: Option<ExportMetricsServiceRequest>,
}

impl Observation {
    pub fn is_empty(&self) -> bool {
        self.traces.is_none() && self.metrics.is_none()
    }
}

pub fn parse_record_time_ns(timestamp: &str) -> Option<u64> {
    let parsed = DateTime::parse_from_rfc3339(timestamp).ok()?;
    u64::try_from(parsed.timestamp_nanos_opt()?).ok()
}

pub fn observe(
    store: &StateStore,
    context: &Context<'_>,
    event: &HookEvent,
) -> Result<Observation, ObserveError> {
    let starts_session = matches!(event, HookEvent::UserPromptSubmit);
    if starts_session {
        store.sweep_expired(context.now_ns);
    }
    let Some(handle) = store.open_session(context.session_id, starts_session)? else {
        return Ok(Observation::default());
    };

    let mut state = match handle.load() {
        LoadedState::Valid(state)
            if state.fingerprint == context.fingerprint && !state.is_expired(context.now_ns) =>
        {
            Some(*state)
        }
        LoadedState::Valid(_) => {
            handle.delete();
            return if starts_session {
                start_session(store, context)
            } else {
                Ok(Observation::default())
            };
        }
        LoadedState::Missing if starts_session => {
            drop(handle);
            return start_session(store, context);
        }
        LoadedState::Missing => None,
        LoadedState::Discarded => {
            handle.delete();
            return Ok(Observation::default());
        }
    };
    let Some(live) = state.as_mut() else {
        handle.delete();
        return Ok(Observation::default());
    };

    let result = apply_event(context, event, live);
    match (&result, event) {
        (_, HookEvent::SessionEnd) => handle.delete(),
        (Err(ObserveError::Transcript(UsageReadError::OffsetBeyondEnd { .. })), _) => {
            handle.delete();
            return Ok(Observation::default());
        }
        (Err(_), _) => {}
        (Ok(_), _) => {
            live.updated_ns = context.now_ns;
            save(&handle, live)?;
        }
    }
    result
}

fn save(handle: &SessionHandle, state: &SessionState) -> Result<(), ObserveError> {
    handle.save(state).map_err(ObserveError::State)
}

fn start_session(store: &StateStore, context: &Context<'_>) -> Result<Observation, ObserveError> {
    let Some(handle) = store.open_session(context.session_id, true)? else {
        return Ok(Observation::default());
    };
    let offset = fs::metadata(context.transcript_path).map_or(0, |metadata| metadata.len());
    let mut state = SessionState::baseline(context.fingerprint, context.now_ns, offset);
    open_turn(&mut state, context.now_ns);
    save(&handle, &state)?;
    Ok(Observation::default())
}

fn open_turn(state: &mut SessionState, now_ns: u64) {
    state.turn_seq += 1;
    state.open_turn = Some(OpenTurn {
        seq: state.turn_seq,
        start_ns: now_ns,
    });
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CloseReason {
    Finished,
    Interrupted,
}

fn apply_event(
    context: &Context<'_>,
    event: &HookEvent,
    state: &mut SessionState,
) -> Result<Observation, ObserveError> {
    match event {
        HookEvent::UserPromptSubmit => {
            let observation = if state.open_turn.is_some() {
                complete_main(context, state, CloseReason::Interrupted)?
            } else {
                Observation::default()
            };
            open_turn(state, context.now_ns);
            Ok(observation)
        }
        HookEvent::Stop | HookEvent::StopFailure | HookEvent::SessionEnd => {
            complete_main(context, state, CloseReason::Finished)
        }
        HookEvent::ToolStart(start) => {
            record_tool_start(state, start, context.now_ns);
            Ok(Observation::default())
        }
        HookEvent::ToolEnd(end) => {
            record_tool_end(state, end, context.now_ns);
            Ok(Observation::default())
        }
        HookEvent::SubagentStart {
            agent_id,
            agent_type,
        } => {
            record_subagent_start(context, state, agent_id, agent_type);
            Ok(Observation::default())
        }
        HookEvent::SubagentStop { agent_id } => complete_subagent(context, state, agent_id),
    }
}

fn record_tool_start(state: &mut SessionState, start: &ToolStart, now_ns: u64) {
    if state
        .tools
        .iter()
        .any(|tool| tool.tool_use_id == start.tool_use_id)
    {
        return;
    }
    if state.tools.len() >= OPEN_TOOLS_CAP {
        state.tools.remove(0);
    }
    state.tools.push(ToolEntry {
        tool_use_id: start.tool_use_id.clone(),
        tool_name: start.tool_name.clone(),
        agent_id: start.agent_id.clone(),
        skill_name: start.skill_name.clone(),
        start_ns: now_ns,
        end_ns: None,
        failed: false,
    });
}

fn record_tool_end(state: &mut SessionState, end: &ToolEnd, now_ns: u64) {
    if let Some(tool) = state
        .tools
        .iter_mut()
        .find(|tool| tool.tool_use_id == end.tool_use_id)
    {
        tool.end_ns = Some(now_ns.max(tool.start_ns));
        tool.failed = end.failed;
        return;
    }
    if state.tools.len() >= OPEN_TOOLS_CAP {
        state.tools.remove(0);
    }
    state.tools.push(ToolEntry {
        tool_use_id: end.tool_use_id.clone(),
        tool_name: end.tool_name.clone(),
        agent_id: end.agent_id.clone(),
        skill_name: None,
        start_ns: now_ns,
        end_ns: Some(now_ns),
        failed: end.failed,
    });
}

fn record_subagent_start(
    context: &Context<'_>,
    state: &mut SessionState,
    agent_id: &str,
    agent_type: &str,
) {
    if state.subagents.contains_key(agent_id) || state.subagents.len() >= OPEN_SUBAGENTS_CAP {
        return;
    }
    let Some(path) =
        claude_subagent_transcript_path(context.transcript_path, context.session_id, agent_id)
    else {
        return;
    };
    let offset = fs::metadata(path).map_or(0, |metadata| metadata.len());
    let (trace, parent) = match &state.open_turn {
        Some(turn) => (
            trace_id(context.session_id, turn.seq),
            Some(turn_span_id(context.session_id, turn.seq)),
        ),
        None => (trace_id(context.session_id, state.turn_seq), None),
    };
    state.subagents.insert(
        agent_id.to_string(),
        SubagentEntry {
            agent_type: agent_type.to_string(),
            start_ns: context.now_ns,
            trace_id: trace,
            parent_span_id: parent,
            checkpoint: Checkpoint {
                offset,
                last_ns: context.now_ns,
            },
            counted_keys: Vec::new(),
            stopped_drains: None,
        },
    );
}

struct Collected {
    spans: Vec<SpanSpec>,
    windows: Vec<MetricWindow>,
}

impl Collected {
    fn into_observation(self, identity: &Identity<'_>) -> Observation {
        Observation {
            traces: build_trace_request(self.spans),
            metrics: build_metrics_request(identity, &self.windows),
        }
    }
}

fn window_time_ns(window: &UsageWindow, now_ns: u64) -> u64 {
    window
        .last_record_timestamp
        .as_deref()
        .and_then(parse_record_time_ns)
        .unwrap_or(now_ns)
}

fn metric_window(
    window: &UsageWindow,
    checkpoint: &Checkpoint,
    time_ns: u64,
    active_cli_nanos: u64,
) -> Option<MetricWindow> {
    if window.turns.is_empty() {
        return None;
    }
    let tokens = window.totals_by_model();
    let costs = estimate_costs(&tokens);
    Some(MetricWindow {
        start_ns: checkpoint.last_ns,
        time_ns,
        tokens,
        costs,
        active_cli_nanos,
    })
}

fn chat_spans(
    identity: &Identity<'_>,
    window: &UsageWindow,
    scope: &str,
    start_ns: u64,
    time_ns: u64,
    trace: [u8; 16],
    parent: [u8; 8],
) -> Vec<SpanSpec> {
    let mut spans = Vec::new();
    for (index, turn) in window.turns.iter().enumerate() {
        for (model, tokens) in &turn.models {
            spans.push(SpanSpec {
                name: format!("chat {model}"),
                trace_id: trace,
                span_id: chat_span_id(identity.session_id, scope, start_ns, index, model),
                parent_span_id: Some(parent),
                start_ns: time_ns,
                end_ns: time_ns,
                outcome: SpanOutcome::Unset,
                kind: SpanKind::Client,
                attributes: chat_attributes(identity, model, tokens),
            });
        }
    }
    spans
}

fn tool_spans(
    identity: &Identity<'_>,
    tools: Vec<ToolEntry>,
    trace: [u8; 16],
    parent: Option<[u8; 8]>,
    fallback_end_ns: u64,
) -> Vec<SpanSpec> {
    tools
        .into_iter()
        .map(|tool| SpanSpec {
            name: format!("execute_tool {}", tool.tool_name),
            trace_id: trace,
            span_id: tool_span_id(identity.session_id, &tool.tool_use_id),
            parent_span_id: parent,
            start_ns: tool.start_ns,
            end_ns: tool.end_ns.unwrap_or(fallback_end_ns).max(tool.start_ns),
            outcome: if tool.failed {
                SpanOutcome::Error
            } else {
                SpanOutcome::Unset
            },
            kind: SpanKind::Internal,
            attributes: tool_attributes(
                identity,
                &ToolAttributes {
                    tool_name: &tool.tool_name,
                    tool_use_id: &tool.tool_use_id,
                    skill_name: tool.skill_name.as_deref(),
                },
            ),
        })
        .collect()
}

fn complete_main(
    context: &Context<'_>,
    state: &mut SessionState,
    reason: CloseReason,
) -> Result<Observation, ObserveError> {
    let counted: HashSet<String> = state.counted_keys.iter().cloned().collect();
    let window = read_usage_window(context.transcript_path, state.main.offset, &counted)?;
    let identity = Identity {
        session_id: context.session_id,
        repository_id: context.repository_id,
        billing_mode: context.billing_mode,
    };
    let time_ns = window_time_ns(&window, context.now_ns);

    let open = state.open_turn.take();
    let mut active_nanos = 0;
    let mut spans = Vec::new();
    let seq = open.as_ref().map_or(state.turn_seq, |turn| turn.seq);
    let trace = trace_id(context.session_id, seq);
    let turn_span = open.as_ref().map(|_| turn_span_id(context.session_id, seq));

    let end_ns = open.as_ref().map(|turn| {
        let end = match reason {
            CloseReason::Finished => context.now_ns,
            CloseReason::Interrupted => time_ns.min(context.now_ns),
        };
        end.max(turn.start_ns)
    });
    if let (Some(turn), Some(end_ns), Some(turn_span)) = (&open, end_ns, turn_span) {
        active_nanos = state.cover_interval(turn.start_ns, end_ns);
        spans.push(SpanSpec {
            name: "claude_code.turn".to_string(),
            trace_id: trace,
            span_id: turn_span,
            parent_span_id: None,
            start_ns: turn.start_ns,
            end_ns,
            outcome: SpanOutcome::Unset,
            kind: SpanKind::Internal,
            attributes: turn_attributes(&identity, window.last_turn_skill_command.as_deref()),
        });
        spans.extend(chat_spans(
            &identity,
            &window,
            "main",
            state.main.last_ns,
            time_ns,
            trace,
            turn_span,
        ));
    } else if state.turn_seq > 0 {
        spans.extend(chat_spans(
            &identity,
            &window,
            "main",
            state.main.last_ns,
            time_ns,
            trace_id(context.session_id, state.turn_seq),
            turn_span_id(context.session_id, state.turn_seq),
        ));
    }

    let (own, delegated): (Vec<ToolEntry>, Vec<ToolEntry>) = std::mem::take(&mut state.tools)
        .into_iter()
        .partition(|tool| {
            tool.agent_id
                .as_ref()
                .is_none_or(|agent_id| !state.subagents.contains_key(agent_id))
        });
    state.tools = delegated;
    spans.extend(tool_spans(
        &identity,
        own,
        trace,
        turn_span,
        end_ns.unwrap_or(context.now_ns),
    ));

    let mut windows = Vec::new();
    if let Some(metrics) = metric_window(&window, &state.main, time_ns, active_nanos) {
        windows.push(metrics);
        state.main.last_ns = time_ns.max(state.main.last_ns);
    }
    state.main.offset = window.next_offset;
    state.remember_counted_keys(&window.counted_keys);
    let drained = drain_stopped_subagents(context, state, &identity);
    spans.extend(drained.spans);
    windows.extend(drained.windows);

    Ok(Collected { spans, windows }.into_observation(&identity))
}

fn complete_subagent(
    context: &Context<'_>,
    state: &mut SessionState,
    agent_id: &str,
) -> Result<Observation, ObserveError> {
    let Some(entry) = state.subagents.get(agent_id).cloned() else {
        return Ok(Observation::default());
    };
    if entry.stopped_drains.is_some() {
        return Ok(Observation::default());
    }
    let counted: HashSet<String> = entry.counted_keys.iter().cloned().collect();
    let window = match read_subagent_usage_window(
        context.transcript_path,
        context.session_id,
        agent_id,
        entry.checkpoint.offset,
        &counted,
    ) {
        Ok(window) => window,
        Err(
            UsageReadError::Unavailable { .. }
            | UsageReadError::OffsetBeyondEnd { .. }
            | UsageReadError::InvalidSubagentPath,
        ) => UsageWindow {
            turns: Vec::new(),
            counted_keys: Vec::new(),
            next_offset: entry.checkpoint.offset,
            last_record_timestamp: None,
            last_turn_skill_command: None,
            oversized_records_skipped: 0,
            stop: super::usage::WindowStop::EndOfTranscript,
        },
        Err(error) => return Err(error.into()),
    };
    let identity = Identity {
        session_id: context.session_id,
        repository_id: context.repository_id,
        billing_mode: context.billing_mode,
    };
    let time_ns = window_time_ns(&window, context.now_ns);
    if let Some(stored) = state.subagents.get_mut(agent_id) {
        stored.stopped_drains = Some(0);
        stored.checkpoint.offset = window.next_offset;
        if !window.turns.is_empty() {
            stored.checkpoint.last_ns = time_ns.max(stored.checkpoint.last_ns);
        }
        stored
            .counted_keys
            .extend(window.counted_keys.iter().cloned());
    }
    let end_ns = context.now_ns.max(entry.start_ns);
    let active_nanos = state.cover_interval(entry.start_ns, end_ns);
    let span_id = subagent_span_id(context.session_id, agent_id);

    let mut spans = vec![SpanSpec {
        name: format!("invoke_agent {}", entry.agent_type),
        trace_id: entry.trace_id,
        span_id,
        parent_span_id: entry.parent_span_id,
        start_ns: entry.start_ns,
        end_ns,
        outcome: SpanOutcome::Unset,
        kind: SpanKind::Internal,
        attributes: subagent_attributes(&identity, agent_id, &entry.agent_type),
    }];
    spans.extend(chat_spans(
        &identity,
        &window,
        agent_id,
        entry.checkpoint.last_ns,
        time_ns,
        entry.trace_id,
        span_id,
    ));
    let (owned, rest): (Vec<ToolEntry>, Vec<ToolEntry>) = std::mem::take(&mut state.tools)
        .into_iter()
        .partition(|tool| tool.agent_id.as_deref() == Some(agent_id));
    state.tools = rest;
    spans.extend(tool_spans(
        &identity,
        owned,
        entry.trace_id,
        Some(span_id),
        end_ns,
    ));

    let windows = metric_window(&window, &entry.checkpoint, time_ns, active_nanos)
        .into_iter()
        .collect();
    Ok(Collected { spans, windows }.into_observation(&identity))
}

fn drain_stopped_subagents(
    context: &Context<'_>,
    state: &mut SessionState,
    identity: &Identity<'_>,
) -> Collected {
    let mut collected = Collected {
        spans: Vec::new(),
        windows: Vec::new(),
    };
    let agent_ids: Vec<String> = state
        .subagents
        .iter()
        .filter(|(_, entry)| entry.stopped_drains.is_some())
        .map(|(agent_id, _)| agent_id.clone())
        .collect();
    for agent_id in agent_ids {
        let Some(entry) = state.subagents.get(&agent_id).cloned() else {
            continue;
        };
        let counted: HashSet<String> = entry.counted_keys.iter().cloned().collect();
        let window = read_subagent_usage_window(
            context.transcript_path,
            context.session_id,
            &agent_id,
            entry.checkpoint.offset,
            &counted,
        )
        .ok();
        let drains = entry.stopped_drains.unwrap_or(0).saturating_add(1);
        if drains >= STOPPED_SUBAGENT_DRAINS {
            state.subagents.remove(&agent_id);
        } else if let Some(stored) = state.subagents.get_mut(&agent_id) {
            stored.stopped_drains = Some(drains);
        }
        let Some(window) = window else {
            continue;
        };
        let time_ns = window_time_ns(&window, context.now_ns);
        if let Some(stored) = state.subagents.get_mut(&agent_id) {
            stored.checkpoint.offset = window.next_offset;
            if !window.turns.is_empty() {
                stored.checkpoint.last_ns = time_ns.max(stored.checkpoint.last_ns);
            }
            stored
                .counted_keys
                .extend(window.counted_keys.iter().cloned());
        }
        collected.spans.extend(chat_spans(
            identity,
            &window,
            &agent_id,
            entry.checkpoint.last_ns,
            time_ns,
            entry.trace_id,
            subagent_span_id(context.session_id, &agent_id),
        ));
        collected
            .windows
            .extend(metric_window(&window, &entry.checkpoint, time_ns, 0));
    }
    collected
}
