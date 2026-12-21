use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::remote_bounds::non_negative_safe_integer;

const CONTRACT_JSON: &str = include_str!("fixtures/control_plane/remote-contract.json");
const CLAUDE_SESSION_ID_PREFIX: &str = "cc_";
const CLAUDE_HARNESS: &str = "claude";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contract {
    source: ContractSource,
    bounds: Bounds,
    enums: BTreeMap<String, Vec<String>>,
    row_keys: RowKeys,
    value_types: BTreeMap<String, FieldRule>,
    parts: Parts,
    observations: Observations,
    identities: Identities,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractSource {
    repository: String,
    pull_request: u64,
    commit: String,
    documents: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bounds {
    id: usize,
    long: usize,
    nested: usize,
    elements: usize,
    payload: usize,
    existing_string_utf16_units: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RowKeys {
    messages: Vec<String>,
    parts: Vec<String>,
    agent_observations: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parts {
    tool: StructuredPart,
    prompt_expansion: StructuredPart,
    subagent_response: SubagentResponsePart,
    unchanged_part_types: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StructuredPart {
    part_types: BTreeMap<String, Vec<String>>,
    text_max_bytes: usize,
    fields: BTreeMap<String, FieldRule>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubagentResponsePart {
    part_type: String,
    message_id_prefix: String,
    class: DataClass,
    encoded_string_max_bytes: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observations {
    subagent_types_require_agent_id: Vec<String>,
    existing_types: BTreeMap<String, BTreeMap<String, FieldRule>>,
    new_types: BTreeMap<String, BTreeMap<String, FieldRule>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identities {
    local_message_id_prefix: String,
    local_observation_id_prefix: String,
    messages: Vec<MessageIdentity>,
    observations: ObservationIdentities,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageIdentity {
    part_type: String,
    status: Option<String>,
    message_id: String,
    roles: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObservationIdentities {
    default: String,
    by_type: BTreeMap<String, String>,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldRule {
    kind: Option<Kind>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    #[serde(default)]
    required: bool,
    class: Option<DataClass>,
    bound: Option<Bound>,
    #[serde(default)]
    new: bool,
    values: Option<Vec<String>>,
    membership: Option<String>,
    #[serde(default)]
    nullable: bool,
    #[serde(default)]
    allow_empty: bool,
    #[serde(default)]
    only_true: bool,
    statuses: Option<Vec<String>>,
    element: Option<Box<FieldRule>>,
    fields: Option<BTreeMap<String, FieldRule>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    String,
    Enum,
    Integer,
    Number,
    Boolean,
    Json,
    Object,
    Array,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(crate) enum DataClass {
    M,
    S,
    #[serde(rename = "M+S")]
    MAndS,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Bound {
    Id,
    Long,
    Nested,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Violation {
    pub(crate) path: String,
    pub(crate) kind: ViolationKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ViolationKind {
    NotJsonObject,
    UnlistedField,
    MissingField,
    WrongKind(Kind),
    NotInEnum(String),
    MustBeTrue,
    NotAllowedForStatus(String),
    UnknownStatus(String),
    UnknownPartType(String),
    UnknownObservationType(String),
    OverBytes {
        bytes: usize,
        max: usize,
    },
    OverUtf16Units {
        units: usize,
        max: usize,
    },
    OverElements {
        count: usize,
        max: usize,
    },
    RowKeys {
        missing: Vec<String>,
        unlisted: Vec<String>,
    },
    UnexpectedValue,
    LocalOnlyIdentity,
    UnmatchedIdentity,
    RoleNotAllowed(String),
    MismatchedPairing,
    MissingAgentId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Regime {
    Part,
    NewObservationField,
    ExistingObservationField,
}

pub(crate) fn contract() -> &'static Contract {
    static CONTRACT: OnceLock<Contract> = OnceLock::new();
    CONTRACT.get_or_init(|| {
        serde_json::from_str(CONTRACT_JSON).expect("remote-contract.json should deserialize")
    })
}

pub(crate) type ProposedPartMetadata = [Option<String>; 3];

pub(crate) fn take_proposed_part_metadata(row: &mut Value) -> ProposedPartMetadata {
    let object = row.as_object_mut().expect("part row is an object");
    ["toolCallId", "agentId", "agentType"].map(|key| {
        object.remove(key).map(|value| {
            value
                .as_str()
                .unwrap_or_else(|| panic!("{key} is a string: {value}"))
                .to_owned()
        })
    })
}

pub(crate) fn check_part_row(row: &Value) -> Vec<Violation> {
    let contract = contract();
    let mut checker = Checker::new(contract);
    let Some(object) = checker.row_object(row, &contract.row_keys.parts) else {
        return checker.violations;
    };
    checker.safe_integer_at(object, "sourceRowId");
    checker.safe_integer_at(object, "generatedAtUnixMs");
    checker.session_id_at(object);
    let (Some(part_type), Some(message_id), Some(text)) = (
        checker.string_at(object, "type"),
        checker.string_at(object, "messageId"),
        checker.string_at(object, "text"),
    ) else {
        return checker.violations;
    };
    checker.part(part_type, message_id, text);
    checker.violations
}

pub(crate) fn check_message_row(message: &Value, part_row: &Value) -> Vec<Violation> {
    let contract = contract();
    let mut checker = Checker::new(contract);
    let Some(object) = checker.row_object(message, &contract.row_keys.messages) else {
        return checker.violations;
    };
    checker.safe_integer_at(object, "sourceRowId");
    for key in ["sessionId", "messageId", "generatedAtUnixMs"] {
        if object.get(key) != part_row.get(key) {
            checker.push(key, ViolationKind::MismatchedPairing);
        }
    }
    let Some(role) = checker.string_at(object, "role") else {
        return checker.violations;
    };
    let (Some(part_type), Some(message_id), Some(text)) = (
        part_row.get("type").and_then(Value::as_str),
        part_row.get("messageId").and_then(Value::as_str),
        part_row.get("text").and_then(Value::as_str),
    ) else {
        checker.push("part", ViolationKind::NotJsonObject);
        return checker.violations;
    };
    let identities = checker.matching_identities(part_type, message_id, text);
    if !identities.is_empty()
        && !identities
            .iter()
            .any(|identity| identity.roles.iter().any(|allowed| allowed == role))
    {
        checker.push("role", ViolationKind::RoleNotAllowed(role.to_owned()));
    }
    checker.violations
}

pub(crate) fn check_part(part_type: &str, message_id: &str, text: &str) -> Vec<Violation> {
    let mut checker = Checker::new(contract());
    checker.part(part_type, message_id, text);
    checker.violations
}

pub(crate) fn check_observation_row(row: &Value) -> Vec<Violation> {
    let contract = contract();
    let mut checker = Checker::new(contract);
    let Some(object) = checker.row_object(row, &contract.row_keys.agent_observations) else {
        return checker.violations;
    };
    checker.safe_integer_at(object, "sourceRowId");
    checker.safe_integer_at(object, "observedAtMs");
    checker.session_id_at(object);
    if object.get("harness").and_then(Value::as_str) != Some(CLAUDE_HARNESS) {
        checker.push("harness", ViolationKind::UnexpectedValue);
    }
    let agent_id = object.get("agentId");
    if !matches!(agent_id, Some(Value::Null | Value::String(_))) {
        checker.push("agentId", ViolationKind::WrongKind(Kind::String));
    }
    let (Some(observation_id), Some(payload)) = (
        checker.string_at(object, "observationId"),
        checker.string_at(object, "payload"),
    ) else {
        return checker.violations;
    };
    let Ok(Value::Object(payload_object)) = serde_json::from_str::<Value>(payload) else {
        checker.push("payload", ViolationKind::NotJsonObject);
        return checker.violations;
    };
    if let Some(observation_type) = checker.payload(&payload_object) {
        let requires_agent_id = contract
            .observations
            .subagent_types_require_agent_id
            .iter()
            .any(|required| required == observation_type);
        if requires_agent_id && agent_id.and_then(Value::as_str).is_none_or(str::is_empty) {
            checker.push("agentId", ViolationKind::MissingAgentId);
        }
        checker.observation_identity(observation_type, observation_id);
    }
    checker.violations
}

pub(crate) fn check_observation_payload(payload: &Value) -> Vec<Violation> {
    let mut checker = Checker::new(contract());
    let Some(object) = payload.as_object() else {
        checker.push("payload", ViolationKind::NotJsonObject);
        return checker.violations;
    };
    checker.payload(object);
    checker.violations
}

pub(crate) fn is_prefixed_session_id(session_id: &str, prefix: &str) -> bool {
    session_id
        .strip_prefix(prefix)
        .is_some_and(|raw_session_id| !raw_session_id.is_empty())
}

pub(crate) fn check_observation_identity(
    observation_type: &str,
    observation_id: &str,
) -> Vec<Violation> {
    let mut checker = Checker::new(contract());
    checker.observation_identity(observation_type, observation_id);
    checker.violations
}

struct Checker<'c> {
    contract: &'c Contract,
    violations: Vec<Violation>,
}

impl<'c> Checker<'c> {
    fn new(contract: &'c Contract) -> Self {
        Self {
            contract,
            violations: Vec::new(),
        }
    }

    fn push(&mut self, path: impl Into<String>, kind: ViolationKind) {
        self.violations.push(Violation {
            path: path.into(),
            kind,
        });
    }

    fn row_object<'v>(
        &mut self,
        row: &'v Value,
        keys: &[String],
    ) -> Option<&'v Map<String, Value>> {
        let Some(object) = row.as_object() else {
            self.push("row", ViolationKind::NotJsonObject);
            return None;
        };
        let missing: Vec<String> = keys
            .iter()
            .filter(|key| !object.contains_key(*key))
            .cloned()
            .collect();
        let unlisted: Vec<String> = object
            .keys()
            .filter(|key| !keys.contains(key))
            .cloned()
            .collect();
        if !missing.is_empty() || !unlisted.is_empty() {
            self.push("row", ViolationKind::RowKeys { missing, unlisted });
        }
        Some(object)
    }

    fn string_at<'v>(&mut self, object: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
        let value = object.get(key)?.as_str();
        if value.is_none() {
            self.push(key, ViolationKind::WrongKind(Kind::String));
        }
        value
    }

    fn safe_integer_at(&mut self, object: &Map<String, Value>, key: &str) {
        if let Some(value) = object.get(key) {
            if !is_safe_integer(value) {
                self.push(key, ViolationKind::WrongKind(Kind::Integer));
            }
        }
    }

    fn session_id_at(&mut self, object: &Map<String, Value>) {
        if let Some(session_id) = self.string_at(object, "sessionId") {
            if !is_prefixed_session_id(session_id, CLAUDE_SESSION_ID_PREFIX) {
                self.push("sessionId", ViolationKind::UnmatchedIdentity);
            }
        }
    }

    fn structured_part(&self, part_type: &str) -> Option<&'c StructuredPart> {
        let parts = &self.contract.parts;
        [&parts.tool, &parts.prompt_expansion]
            .into_iter()
            .find(|part| part.part_types.contains_key(part_type))
    }

    fn is_subagent_response(&self, part_type: &str, message_id: &str) -> bool {
        let subagent = &self.contract.parts.subagent_response;
        part_type == subagent.part_type && message_id.starts_with(&subagent.message_id_prefix)
    }

    fn part(&mut self, part_type: &str, message_id: &str, text: &str) {
        if let Some(shape) = self.structured_part(part_type) {
            if text.len() > shape.text_max_bytes {
                self.push(
                    "text",
                    ViolationKind::OverBytes {
                        bytes: text.len(),
                        max: shape.text_max_bytes,
                    },
                );
            }
            let Ok(Value::Object(object)) = serde_json::from_str::<Value>(text) else {
                self.push("text", ViolationKind::NotJsonObject);
                return;
            };
            let statuses = &shape.part_types[part_type];
            let status = object.get("status").and_then(Value::as_str);
            if !statuses.is_empty() {
                if let Some(status) = status {
                    if !statuses.iter().any(|allowed| allowed == status) {
                        self.push(
                            "text.status",
                            ViolationKind::UnknownStatus(status.to_owned()),
                        );
                    }
                }
            }
            self.fields(&shape.fields, &object, "text", status, &[], |_| {
                Regime::Part
            });
        } else if self.is_subagent_response(part_type, message_id) {
            let max = self
                .contract
                .parts
                .subagent_response
                .encoded_string_max_bytes;
            let bytes = encoded_bytes(&Value::String(text.to_owned()));
            if bytes > max {
                self.push("text", ViolationKind::OverBytes { bytes, max });
            }
        } else if !self
            .contract
            .parts
            .unchanged_part_types
            .iter()
            .any(|unchanged| unchanged == part_type)
        {
            self.push("type", ViolationKind::UnknownPartType(part_type.to_owned()));
            return;
        }
        self.message_identity(part_type, message_id, text);
    }

    fn message_identity(&mut self, part_type: &str, message_id: &str, text: &str) {
        if message_id.starts_with(&self.contract.identities.local_message_id_prefix) {
            self.push("messageId", ViolationKind::LocalOnlyIdentity);
        } else if self
            .matching_identities(part_type, message_id, text)
            .is_empty()
        {
            self.push("messageId", ViolationKind::UnmatchedIdentity);
        }
    }

    fn matching_identities(
        &self,
        part_type: &str,
        message_id: &str,
        text: &str,
    ) -> Vec<&'c MessageIdentity> {
        let structured = self
            .structured_part(part_type)
            .and_then(|_| serde_json::from_str::<Value>(text).ok());
        let field = |name: &str| {
            structured
                .as_ref()
                .and_then(|object| object.get(name))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let status = field("status");
        let tool_use_id = field("tool_use_id");
        self.contract
            .identities
            .messages
            .iter()
            .filter(|identity| identity.part_type == part_type)
            .filter(|identity| {
                identity
                    .status
                    .as_ref()
                    .is_none_or(|expected| status.as_ref() == Some(expected))
            })
            .filter(|identity| {
                template_matches(&identity.message_id, message_id, tool_use_id.as_deref())
            })
            .collect()
    }

    fn observation_identity(&mut self, observation_type: &str, observation_id: &str) {
        let identities = &self.contract.identities;
        if observation_id.starts_with(&identities.local_observation_id_prefix) {
            self.push("observationId", ViolationKind::LocalOnlyIdentity);
            return;
        }
        let template = identities
            .observations
            .by_type
            .get(observation_type)
            .unwrap_or(&identities.observations.default);
        if !template_matches(template, observation_id, None) {
            self.push("observationId", ViolationKind::UnmatchedIdentity);
        }
    }

    fn payload<'v>(&mut self, object: &'v Map<String, Value>) -> Option<&'v str> {
        let observations = &self.contract.observations;
        let Some(type_value) = object.get("type") else {
            self.push("payload.type", ViolationKind::MissingField);
            return None;
        };
        let Some(observation_type) = type_value.as_str() else {
            self.push("payload.type", ViolationKind::WrongKind(Kind::String));
            return None;
        };
        let (rules, all_new) =
            if let Some(rules) = observations.existing_types.get(observation_type) {
                (rules, false)
            } else if let Some(rules) = observations.new_types.get(observation_type) {
                (rules, true)
            } else {
                self.push(
                    "payload.type",
                    ViolationKind::UnknownObservationType(observation_type.to_owned()),
                );
                return None;
            };
        let regime = |rule: &FieldRule| {
            if all_new || rule.new {
                Regime::NewObservationField
            } else {
                Regime::ExistingObservationField
            }
        };
        self.fields(rules, object, "payload", None, &["type"], regime);

        let max = self.contract.bounds.payload;
        let has_new_content = rules.iter().any(|(name, rule)| {
            (all_new || rule.new)
                && matches!(rule.class, Some(DataClass::S | DataClass::MAndS))
                && object.get(name).is_some_and(|value| !value.is_null())
        });
        let bytes = self.stored_payload_bytes(rules, object);
        if bytes > max && has_new_content {
            self.push("payload", ViolationKind::OverBytes { bytes, max });
        }
        Some(observation_type)
    }

    fn stored_payload_bytes(
        &self,
        rules: &'c BTreeMap<String, FieldRule>,
        object: &Map<String, Value>,
    ) -> usize {
        let stored: Map<String, Value> = object
            .iter()
            .map(|(name, value)| {
                let stored_as_text = !value.is_null()
                    && rules
                        .get(name)
                        .is_some_and(|rule| self.shape(rule).kind == Some(Kind::Json));
                let stored_value = if stored_as_text {
                    Value::String(value.to_string())
                } else {
                    value.clone()
                };
                (name.clone(), stored_value)
            })
            .collect();
        encoded_bytes(&Value::Object(stored))
    }

    fn fields(
        &mut self,
        rules: &'c BTreeMap<String, FieldRule>,
        object: &Map<String, Value>,
        path: &str,
        status: Option<&str>,
        skip: &[&str],
        regime: impl Fn(&FieldRule) -> Regime,
    ) {
        for (name, value) in object {
            if skip.contains(&name.as_str()) {
                continue;
            }
            let field_path = format!("{path}.{name}");
            let Some(rule) = rules.get(name) else {
                self.push(field_path, ViolationKind::UnlistedField);
                continue;
            };
            if let (Some(allowed), Some(status)) = (&rule.statuses, status) {
                if !allowed.iter().any(|allowed| allowed == status) {
                    self.push(
                        field_path.clone(),
                        ViolationKind::NotAllowedForStatus(status.to_owned()),
                    );
                }
            }
            let regime = regime(rule);
            if value.is_null() {
                if rule.nullable || (regime != Regime::Part && !rule.required) {
                    continue;
                }
                if regime != Regime::Part {
                    self.push(field_path, ViolationKind::MissingField);
                    continue;
                }
            }
            self.value(rule, value, &field_path, regime);
        }
        for (name, rule) in rules {
            if rule.required && !object.contains_key(name) {
                self.push(format!("{path}.{name}"), ViolationKind::MissingField);
            }
        }
    }

    fn shape(&self, rule: &'c FieldRule) -> &'c FieldRule {
        rule.reference.as_ref().map_or(rule, |reference| {
            self.contract
                .value_types
                .get(reference)
                .unwrap_or_else(|| panic!("unknown value type reference {reference}"))
        })
    }

    fn value(&mut self, rule: &'c FieldRule, value: &Value, path: &str, regime: Regime) {
        let shape = self.shape(rule);
        let kind = shape.kind.expect("contract value rule should name a kind");
        let bounded = regime != Regime::ExistingObservationField;
        match kind {
            Kind::String => self.string_value(rule, value, path, bounded),
            Kind::Enum => {
                let Some(string) = value.as_str() else {
                    self.push(path, ViolationKind::WrongKind(kind));
                    return;
                };
                let values = shape.values.as_ref().expect("enum rule should list values");
                if !values.iter().any(|allowed| allowed == string) {
                    self.push(path, ViolationKind::NotInEnum(string.to_owned()));
                }
            }
            Kind::Integer => {
                if !is_safe_integer(value) {
                    self.push(path, ViolationKind::WrongKind(kind));
                }
            }
            Kind::Number => {
                if !value
                    .as_f64()
                    .is_some_and(|number| number.is_finite() && number >= 0.0)
                {
                    self.push(path, ViolationKind::WrongKind(kind));
                }
            }
            Kind::Boolean => match value.as_bool() {
                None => self.push(path, ViolationKind::WrongKind(kind)),
                Some(false) if rule.only_true => self.push(path, ViolationKind::MustBeTrue),
                Some(_) => {}
            },
            Kind::Json => {
                if bounded {
                    self.byte_bound(rule.bound, value, path);
                }
            }
            Kind::Object => {
                let Some(object) = value.as_object() else {
                    self.push(path, ViolationKind::WrongKind(kind));
                    return;
                };
                if bounded {
                    self.nested_bound(value, path);
                }
                let fields = shape
                    .fields
                    .as_ref()
                    .expect("object rule should list fields");
                self.fields(fields, object, path, None, &[], |_| regime);
            }
            Kind::Array => self.array_value(shape, value, path, regime),
        }
    }

    fn string_value(&mut self, rule: &FieldRule, value: &Value, path: &str, bounded: bool) {
        let Some(string) = value.as_str() else {
            self.push(path, ViolationKind::WrongKind(Kind::String));
            return;
        };
        if string.is_empty() && !rule.allow_empty {
            self.push(path, ViolationKind::WrongKind(Kind::String));
        }
        if bounded {
            self.byte_bound(rule.bound, value, path);
        } else {
            let units = string.encode_utf16().count();
            let max = self.contract.bounds.existing_string_utf16_units;
            if units > max {
                self.push(path, ViolationKind::OverUtf16Units { units, max });
            }
        }
    }

    fn array_value(&mut self, shape: &'c FieldRule, value: &Value, path: &str, regime: Regime) {
        let Some(elements) = value.as_array() else {
            self.push(path, ViolationKind::WrongKind(Kind::Array));
            return;
        };
        if regime != Regime::ExistingObservationField {
            let max = self.contract.bounds.elements;
            if elements.len() > max {
                self.push(
                    path,
                    ViolationKind::OverElements {
                        count: elements.len(),
                        max,
                    },
                );
            }
            self.nested_bound(value, path);
        }
        let element_rule = shape
            .element
            .as_deref()
            .expect("array rule should name an element");
        for (index, element) in elements.iter().enumerate() {
            let element_path = format!("{path}[{index}]");
            if element.is_null() {
                self.push(element_path, ViolationKind::WrongKind(Kind::Json));
                continue;
            }
            self.value(element_rule, element, &element_path, regime);
        }
    }

    fn byte_bound(&mut self, bound: Option<Bound>, value: &Value, path: &str) {
        let bounds = &self.contract.bounds;
        let max = match bound {
            Some(Bound::Id) => bounds.id,
            Some(Bound::Long) => bounds.long,
            Some(Bound::Nested) => bounds.nested,
            None => return,
        };
        let bytes = encoded_bytes(value);
        if bytes > max {
            self.push(path, ViolationKind::OverBytes { bytes, max });
        }
    }

    fn nested_bound(&mut self, value: &Value, path: &str) {
        let max = self.contract.bounds.nested;
        let bytes = encoded_bytes(value);
        if bytes > max {
            self.push(path, ViolationKind::OverBytes { bytes, max });
        }
    }
}

pub(crate) fn encoded_bytes(value: &Value) -> usize {
    serde_json::to_string(value)
        .expect("a JSON value should serialize")
        .len()
}

fn is_safe_integer(value: &Value) -> bool {
    value
        .as_number()
        .and_then(non_negative_safe_integer)
        .is_some()
}

fn template_matches(template: &str, value: &str, tool_use_id: Option<&str>) -> bool {
    let Some(start) = template.find('<') else {
        return template == value;
    };
    let end = start
        + template[start..]
            .find('>')
            .expect("identity placeholder should close");
    let Some(rest) = value.strip_prefix(&template[..start]) else {
        return false;
    };
    let placeholder = &template[start + 1..end];
    let rest_template = &template[end + 1..];
    rest.char_indices()
        .map(|(index, _)| index)
        .chain([rest.len()])
        .any(|split| {
            let (candidate, tail) = rest.split_at(split);
            placeholder_accepts(placeholder, candidate, tool_use_id)
                && template_matches(rest_template, tail, tool_use_id)
        })
}

fn placeholder_accepts(placeholder: &str, candidate: &str, tool_use_id: Option<&str>) -> bool {
    match placeholder {
        "uuidv7" => Uuid::try_parse(candidate).is_ok_and(|uuid| {
            uuid.get_version_num() == 7 && uuid.hyphenated().to_string() == candidate
        }),
        "sha256" => {
            candidate.len() == 64
                && candidate
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }
        "tool_use_id" => {
            !candidate.is_empty() && tool_use_id.is_none_or(|expected| expected == candidate)
        }
        "agent_id" => !candidate.is_empty(),
        other => panic!("unknown identity placeholder <{other}>"),
    }
}

mod tests;
