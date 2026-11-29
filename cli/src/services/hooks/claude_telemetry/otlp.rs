//! Pure OTLP trace and metrics request builders.
//!
//! Every attribute passes through [`Attributes`], which keeps only keys in
//! [`ALLOWED_ATTRIBUTE_KEYS`]. Span and metric identifiers are deterministic.

use std::collections::BTreeMap;

use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{
    metric, number_data_point, AggregationTemporality, Metric, NumberDataPoint, ResourceMetrics,
    ScopeMetrics, Sum,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{
    span::SpanKind, status::StatusCode, ResourceSpans, ScopeSpans, Span, Status,
};
use sha2::{Digest, Sha256};

use super::pricing::{BillingMode, CostCoverage, ModelCost};
use super::usage::TokenMeasurement;

pub const SCOPE_NAME: &str = "sce.claude_telemetry";
pub const SERVICE_NAME: &str = "claude-code";
pub const METRIC_TOKEN_USAGE: &str = "claude_code.token.usage";
pub const METRIC_COST_USAGE: &str = "claude_code.cost.usage";
pub const METRIC_ACTIVE_TIME: &str = "claude_code.active_time.total";
pub const COST_BASIS: &str = "list_price_estimate";

pub mod key {
    pub const SERVICE_NAME: &str = "service.name";
    pub const SESSION_ID: &str = "session.id";
    pub const CONVERSATION_ID: &str = "gen_ai.conversation.id";
    pub const REPOSITORY_URL: &str = "vcs.repository.url.full";
    pub const OPERATION_NAME: &str = "gen_ai.operation.name";
    pub const PROVIDER_NAME: &str = "gen_ai.provider.name";
    pub const AGENT_NAME: &str = "gen_ai.agent.name";
    pub const AGENT_ID: &str = "gen_ai.agent.id";
    pub const REQUEST_MODEL: &str = "gen_ai.request.model";
    pub const INPUT_TOKENS: &str = "gen_ai.usage.input_tokens";
    pub const OUTPUT_TOKENS: &str = "gen_ai.usage.output_tokens";
    pub const CACHE_READ_TOKENS: &str = "gen_ai.usage.cache_read.input_tokens";
    pub const CACHE_CREATION_TOKENS: &str = "gen_ai.usage.cache_creation.input_tokens";
    pub const TOOL_NAME: &str = "gen_ai.tool.name";
    pub const TOOL_CALL_ID: &str = "gen_ai.tool.call.id";
    pub const MCP_SERVER_NAME: &str = "mcp.server.name";
    pub const SKILL_NAME: &str = "claude_code.skill.name";
    pub const MODEL: &str = "model";
    pub const TYPE: &str = "type";
    pub const COST_BASIS: &str = "sce.cost.basis";
    pub const COST_COVERAGE: &str = "sce.cost.coverage";
    pub const BILLING_MODE: &str = "sce.billing_mode";
}

pub const ALLOWED_ATTRIBUTE_KEYS: &[&str] = &[
    key::SERVICE_NAME,
    key::SESSION_ID,
    key::CONVERSATION_ID,
    key::REPOSITORY_URL,
    key::OPERATION_NAME,
    key::PROVIDER_NAME,
    key::AGENT_NAME,
    key::AGENT_ID,
    key::REQUEST_MODEL,
    key::INPUT_TOKENS,
    key::OUTPUT_TOKENS,
    key::CACHE_READ_TOKENS,
    key::CACHE_CREATION_TOKENS,
    key::TOOL_NAME,
    key::TOOL_CALL_ID,
    key::MCP_SERVER_NAME,
    key::SKILL_NAME,
    key::MODEL,
    key::TYPE,
    key::COST_BASIS,
    key::COST_COVERAGE,
    key::BILLING_MODE,
];

#[derive(Clone, Debug, Default)]
pub struct Attributes(Vec<KeyValue>);

impl Attributes {
    #[must_use]
    pub fn string(mut self, name: &'static str, value: &str) -> Self {
        if ALLOWED_ATTRIBUTE_KEYS.contains(&name) {
            self.0.push(KeyValue {
                key: name.to_string(),
                key_strindex: 0,
                value: Some(AnyValue {
                    value: Some(any_value::Value::StringValue(value.to_string())),
                }),
            });
        }
        self
    }

    #[must_use]
    pub fn int(mut self, name: &'static str, value: u64) -> Self {
        if ALLOWED_ATTRIBUTE_KEYS.contains(&name) {
            self.0.push(KeyValue {
                key: name.to_string(),
                key_strindex: 0,
                value: Some(AnyValue {
                    value: Some(any_value::Value::IntValue(
                        i64::try_from(value).unwrap_or(i64::MAX),
                    )),
                }),
            });
        }
        self
    }

    #[must_use]
    pub fn optional_string(self, name: &'static str, value: Option<&str>) -> Self {
        match value {
            Some(value) => self.string(name, value),
            None => self,
        }
    }

    #[must_use]
    pub fn optional_int(self, name: &'static str, value: Option<u64>) -> Self {
        match value {
            Some(value) => self.int(name, value),
            None => self,
        }
    }

    fn into_key_values(self) -> Vec<KeyValue> {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity<'a> {
    pub session_id: &'a str,
    pub repository_id: &'a str,
    pub billing_mode: BillingMode,
}

impl Identity<'_> {
    fn resource() -> Resource {
        Resource {
            attributes: Attributes::default()
                .string(key::SERVICE_NAME, SERVICE_NAME)
                .into_key_values(),
            ..Resource::default()
        }
    }

    fn correlation(&self) -> Attributes {
        Attributes::default()
            .string(key::SESSION_ID, self.session_id)
            .string(key::REPOSITORY_URL, self.repository_id)
    }

    fn scope() -> InstrumentationScope {
        InstrumentationScope {
            name: SCOPE_NAME.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            ..InstrumentationScope::default()
        }
    }
}

pub fn derive_id<const N: usize>(parts: &[&str]) -> [u8; N] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let mut id = [0u8; N];
    id.copy_from_slice(&digest[..N]);
    if id.iter().all(|byte| *byte == 0) {
        id[N - 1] = 1;
    }
    id
}

pub fn trace_id(session_id: &str, turn_seq: u64) -> [u8; 16] {
    derive_id(&[session_id, "trace", &turn_seq.to_string()])
}

pub fn turn_span_id(session_id: &str, turn_seq: u64) -> [u8; 8] {
    derive_id(&[session_id, "turn", &turn_seq.to_string()])
}

pub fn tool_span_id(session_id: &str, tool_use_id: &str) -> [u8; 8] {
    derive_id(&[session_id, "tool", tool_use_id])
}

pub fn subagent_span_id(session_id: &str, agent_id: &str) -> [u8; 8] {
    derive_id(&[session_id, "agent", agent_id])
}

pub fn chat_span_id(
    session_id: &str,
    scope: &str,
    window_start_ns: u64,
    index: usize,
    model: &str,
) -> [u8; 8] {
    derive_id(&[
        session_id,
        "chat",
        scope,
        &window_start_ns.to_string(),
        &index.to_string(),
        model,
    ])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpanOutcome {
    Unset,
    Error,
}

#[derive(Clone, Debug)]
pub struct SpanSpec {
    pub name: String,
    pub trace_id: [u8; 16],
    pub span_id: [u8; 8],
    pub parent_span_id: Option<[u8; 8]>,
    pub start_ns: u64,
    pub end_ns: u64,
    pub outcome: SpanOutcome,
    pub kind: SpanKind,
    pub attributes: Attributes,
}

pub fn turn_attributes(identity: &Identity<'_>, skill_name: Option<&str>) -> Attributes {
    identity
        .correlation()
        .string(key::CONVERSATION_ID, identity.session_id)
        .string(key::BILLING_MODE, identity.billing_mode.as_str())
        .string(key::PROVIDER_NAME, "anthropic")
        .string(key::AGENT_NAME, SERVICE_NAME)
        .string(key::OPERATION_NAME, "invoke_agent")
        .optional_string(key::SKILL_NAME, skill_name)
}

pub fn chat_attributes(
    identity: &Identity<'_>,
    model: &str,
    tokens: &TokenMeasurement,
) -> Attributes {
    identity
        .correlation()
        .string(key::CONVERSATION_ID, identity.session_id)
        .string(key::OPERATION_NAME, "chat")
        .string(key::PROVIDER_NAME, "anthropic")
        .string(key::REQUEST_MODEL, model)
        .optional_int(key::INPUT_TOKENS, tokens.input)
        .optional_int(key::OUTPUT_TOKENS, tokens.output)
        .optional_int(key::CACHE_READ_TOKENS, tokens.cache_read)
        .optional_int(key::CACHE_CREATION_TOKENS, tokens.cache_creation)
}

pub struct ToolAttributes<'a> {
    pub tool_name: &'a str,
    pub tool_use_id: &'a str,
    pub skill_name: Option<&'a str>,
}

pub fn tool_attributes(identity: &Identity<'_>, tool: &ToolAttributes<'_>) -> Attributes {
    identity
        .correlation()
        .string(key::CONVERSATION_ID, identity.session_id)
        .string(key::OPERATION_NAME, "execute_tool")
        .string(key::TOOL_NAME, tool.tool_name)
        .string(key::TOOL_CALL_ID, tool.tool_use_id)
        .optional_string(key::MCP_SERVER_NAME, mcp_server_name(tool.tool_name))
        .optional_string(key::SKILL_NAME, tool.skill_name)
}

pub fn subagent_attributes(
    identity: &Identity<'_>,
    agent_id: &str,
    agent_type: &str,
) -> Attributes {
    identity
        .correlation()
        .string(key::CONVERSATION_ID, identity.session_id)
        .string(key::OPERATION_NAME, "invoke_agent")
        .string(key::PROVIDER_NAME, "anthropic")
        .string(key::AGENT_NAME, agent_type)
        .string(key::AGENT_ID, agent_id)
}

pub fn mcp_server_name(tool_name: &str) -> Option<&str> {
    let rest = tool_name.strip_prefix("mcp__")?;
    let server = rest.split("__").next()?;
    (!server.is_empty()).then_some(server)
}

pub fn build_trace_request(spans: Vec<SpanSpec>) -> Option<ExportTraceServiceRequest> {
    if spans.is_empty() {
        return None;
    }
    let spans = spans
        .into_iter()
        .map(|spec| Span {
            trace_id: spec.trace_id.to_vec(),
            span_id: spec.span_id.to_vec(),
            parent_span_id: spec
                .parent_span_id
                .map(|id| id.to_vec())
                .unwrap_or_default(),
            name: spec.name,
            kind: spec.kind as i32,
            start_time_unix_nano: spec.start_ns,
            end_time_unix_nano: spec.end_ns.max(spec.start_ns),
            attributes: spec.attributes.into_key_values(),
            status: Some(Status {
                code: match spec.outcome {
                    SpanOutcome::Unset => StatusCode::Unset,
                    SpanOutcome::Error => StatusCode::Error,
                } as i32,
                message: String::new(),
            }),
            ..Span::default()
        })
        .collect();
    Some(ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Identity::resource()),
            scope_spans: vec![ScopeSpans {
                scope: Some(Identity::scope()),
                spans,
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    })
}

#[derive(Clone, Debug)]
pub struct MetricWindow {
    pub start_ns: u64,
    pub time_ns: u64,
    pub tokens: BTreeMap<String, TokenMeasurement>,
    pub costs: Vec<ModelCost>,
    pub active_cli_nanos: u64,
}

#[allow(clippy::cast_precision_loss)]
pub fn build_metrics_request(
    identity: &Identity<'_>,
    windows: &[MetricWindow],
) -> Option<ExportMetricsServiceRequest> {
    let mut token_points = Vec::new();
    let mut cost_points = Vec::new();
    let mut active_points = Vec::new();

    for window in windows {
        let time_ns = window.time_ns.max(window.start_ns);
        let point = |attributes: Attributes, value: number_data_point::Value| NumberDataPoint {
            attributes: attributes.into_key_values(),
            start_time_unix_nano: window.start_ns,
            time_unix_nano: time_ns,
            value: Some(value),
            ..NumberDataPoint::default()
        };

        for (model, tokens) in &window.tokens {
            for (token_type, value) in [
                ("input", tokens.input),
                ("output", tokens.output),
                ("cacheRead", tokens.cache_read),
                ("cacheCreation", tokens.cache_creation),
            ] {
                let Some(value) = value else { continue };
                token_points.push(point(
                    identity
                        .correlation()
                        .string(key::MODEL, model)
                        .string(key::TYPE, token_type),
                    number_data_point::Value::AsInt(i64::try_from(value).unwrap_or(i64::MAX)),
                ));
            }
        }
        for cost in &window.costs {
            cost_points.push(point(
                identity
                    .correlation()
                    .string(key::MODEL, &cost.model)
                    .string(key::COST_BASIS, COST_BASIS)
                    .string(key::COST_COVERAGE, cost.coverage.as_str())
                    .string(key::BILLING_MODE, identity.billing_mode.as_str()),
                number_data_point::Value::AsDouble(micro_usd_to_usd(cost)),
            ));
        }
        if window.active_cli_nanos > 0 {
            active_points.push(point(
                identity.correlation().string(key::TYPE, "cli"),
                number_data_point::Value::AsDouble(window.active_cli_nanos as f64 / 1e9),
            ));
        }
    }

    let metrics: Vec<Metric> = [
        (METRIC_TOKEN_USAGE, "tokens", token_points),
        (METRIC_COST_USAGE, "USD", cost_points),
        (METRIC_ACTIVE_TIME, "s", active_points),
    ]
    .into_iter()
    .filter(|(_, _, points)| !points.is_empty())
    .map(|(name, unit, data_points)| delta_sum(name, unit, data_points))
    .collect();
    if metrics.is_empty() {
        return None;
    }
    Some(ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(Identity::resource()),
            scope_metrics: vec![ScopeMetrics {
                scope: Some(Identity::scope()),
                metrics,
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    })
}

#[allow(clippy::cast_precision_loss)]
fn micro_usd_to_usd(cost: &ModelCost) -> f64 {
    match cost.coverage {
        CostCoverage::Complete => cost.micro_usd as f64 / 1e6,
        CostCoverage::Incomplete => 0.0,
    }
}

fn delta_sum(name: &str, unit: &str, data_points: Vec<NumberDataPoint>) -> Metric {
    Metric {
        name: name.to_string(),
        unit: unit.to_string(),
        data: Some(metric::Data::Sum(Sum {
            data_points,
            aggregation_temporality: AggregationTemporality::Delta as i32,
            is_monotonic: true,
        })),
        ..Metric::default()
    }
}
