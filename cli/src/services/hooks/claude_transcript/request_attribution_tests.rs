use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Cursor;

use chrono::DateTime;
use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};
use serde_json::{json, Value};

use super::request_attribution::{
    ClaudeTranscriptRequest, TranscriptChainIndex, TurnWalkMemo, WalkError,
    CLAUDE_TURN_WALK_MAX_STEPS,
};
use super::{
    read_usage_from, ClaudeTranscriptKind, ClaudeUsageRecordOrigin, UsageTranscriptRecord,
    CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES,
};
use crate::services::hooks::claude_fixture::claude_transcript_fixture;

pub(crate) struct ExpectedRequest {
    pub(crate) fixture: &'static str,
    pub(crate) message_id: &'static str,
    pub(crate) prompt_id: Option<&'static str>,
    pub(crate) api_request_id: &'static str,
    pub(crate) provider_request_id: &'static str,
    pub(crate) started_at: Option<&'static str>,
    pub(crate) fork_copy_of: Option<&'static str>,
    pub(crate) agent_id: Option<&'static str>,
}

// Transcribed from context/reports/harness-capabilities/fixtures/claude/CL-E31/correlation-matrix.json,
// which the research computed on the raw (unsanitized) transcripts.
pub(crate) const CORRELATION_MATRIX: &[ExpectedRequest] = &[
    ExpectedRequest {
        fixture: "CL-E31-A",
        message_id: "msg_011Ci3dm1MnmPf8N1wAkZera",
        prompt_id: Some("c9c65e63-6ce6-49a2-858d-24bb1b5ad121"),
        api_request_id: "b71dae9d-471b-49d9-aa5c-d1d5c6d2fdc8",
        provider_request_id: "req_011Ci3dm1G5fn6HRgxUHQwRC",
        started_at: Some("2026-12-15T14:02:01.992Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-A",
        message_id: "msg_011Ci3dm5cGvXAkiJx1xND9E",
        prompt_id: Some("c9c65e63-6ce6-49a2-858d-24bb1b5ad121"),
        api_request_id: "6283e516-9b1f-4083-afcd-bfb0bace1f63",
        provider_request_id: "req_011Ci3dm5WZvNLpUuWM94Ryt",
        started_at: Some("2026-12-15T14:02:03.014Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-A",
        message_id: "msg_011Ci3dm9ecQdg4RFuUSc6kZ",
        prompt_id: Some("c9c65e63-6ce6-49a2-858d-24bb1b5ad121"),
        api_request_id: "bbd0aec4-460d-4a76-b931-7e9261f67c55",
        provider_request_id: "req_011Ci3dm9USsjhMxBn6XtAqs",
        started_at: Some("2026-12-15T14:02:03.929Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-A",
        message_id: "msg_011Ci3dmDivyzQ5foJsqCrLn",
        prompt_id: Some("faabc810-5b19-436c-9105-fbaa7f1d9ce0"),
        api_request_id: "c3722823-85b1-4797-9d12-c4f00b620abc",
        provider_request_id: "req_011Ci3dmDcUtXvraefDpbh1n",
        started_at: Some("2026-12-15T14:02:04.896Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-A",
        message_id: "msg_011Ci3dmHB3X8AkyqDHVMq6t",
        prompt_id: Some("4c27b2dc-8dcd-4298-b7e1-902408d6188f"),
        api_request_id: "d9e2549b-f7d8-4d09-91d3-a1f911df34ec",
        provider_request_id: "req_011Ci3dmH4bYkDBiM7rzvnRX",
        started_at: Some("2026-12-15T14:02:05.703Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-A",
        message_id: "msg_011Ci3dmLi7rxZGR8P7vgdtp",
        prompt_id: Some("387f9f8a-d7eb-4c22-b0d2-da3368e0b6a0"),
        api_request_id: "0df495d0-c375-49f2-8c61-ab88a644b445",
        provider_request_id: "req_011Ci3dmLdAAHHF1JtB9Xunz",
        started_at: Some("2026-12-15T14:02:06.547Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-A",
        message_id: "msg_011Ci3dmS5ae8LstQMBStELN",
        prompt_id: Some("387f9f8a-d7eb-4c22-b0d2-da3368e0b6a0"),
        api_request_id: "e80c6817-1c92-46d0-a9f2-6637ce394a52",
        provider_request_id: "req_011Ci3dmRz7vV2jDGdAkmWmK",
        started_at: Some("2026-12-15T14:02:07.801Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-A",
        message_id: "msg_011Ci3dsmvbciGFqGMB64DoN",
        prompt_id: Some("a3d53c7a-efa7-4eb4-8c3f-6b0858a6e1c9"),
        api_request_id: "a9c9cd15-d16b-4883-9223-67a21197b1ed",
        provider_request_id: "req_011Ci3dsmkgK7BXCKdyVGm5w",
        started_at: Some("2026-12-15T14:03:33.796Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-A",
        message_id: "msg_011Ci3dtSa3U2Vodjh1UVaNJ",
        prompt_id: Some("bb9f0abe-973f-473e-8fb3-2ea0220d4ae1"),
        api_request_id: "ebe9807c-74a3-419e-82aa-64478ef1551d",
        provider_request_id: "req_011Ci3dtSW5AZiLWxGVDyNim",
        started_at: Some("2026-12-15T14:03:42.856Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-A",
        message_id: "msg_011Ci3dtWcNx5PmSuNLWT3Ft",
        prompt_id: Some("bb9f0abe-973f-473e-8fb3-2ea0220d4ae1"),
        api_request_id: "0d2d6f9a-3ea8-41b4-a054-b066c4d0a255",
        provider_request_id: "req_011Ci3dtWSi3pww412pzhJqF",
        started_at: Some("2026-12-15T14:03:43.801Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-B",
        message_id: "msg_011Ci3docSUTFLdh2UHAib6p",
        prompt_id: Some("ee80230a-4969-4ce0-aa35-f71046ddfe0c"),
        api_request_id: "7d9ea7fb-5c65-4ae4-8618-8f91b54515de",
        provider_request_id: "req_011Ci3docJHwdDLLp27vyFuf",
        started_at: Some("2026-12-15T14:02:37.320Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-B",
        message_id: "msg_011Ci3doiNRAt4nJzTrwxAGi",
        prompt_id: Some("ee80230a-4969-4ce0-aa35-f71046ddfe0c"),
        api_request_id: "3e4a1fde-a004-492c-af7e-5ac5daa55d21",
        provider_request_id: "req_011Ci3doiHTPGCjTLsLsccyk",
        started_at: Some("2026-12-15T14:02:38.664Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-B",
        message_id: "msg_011Ci3dosaocCqx9zHi16pHB",
        prompt_id: Some("a920dd81-6725-43e8-ba9a-e84820b87f8f"),
        api_request_id: "ec47eba2-f13f-4060-888e-0b3e2b02d9d2",
        provider_request_id: "req_011Ci3dosUbs4it5qCYVyP2P",
        started_at: Some("2026-12-15T14:02:40.900Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-B-subagent",
        message_id: "msg_011Ci3doi4ZeHEf3J6Xr6LJc",
        prompt_id: Some("ee80230a-4969-4ce0-aa35-f71046ddfe0c"),
        api_request_id: "06bcd38f-ec6d-4728-b8f2-45d0533c0cbd",
        provider_request_id: "req_011Ci3dohzqobWz9Cpeej333",
        started_at: Some("2026-12-15T14:02:38.654Z"),
        fork_copy_of: None,
        agent_id: Some("a2064ec8d17ac8933"),
    },
    ExpectedRequest {
        fixture: "CL-E31-B-subagent",
        message_id: "msg_011Ci3dooC8Y3U7NsLSBFMm4",
        prompt_id: Some("ee80230a-4969-4ce0-aa35-f71046ddfe0c"),
        api_request_id: "5efca32d-1973-433b-83a6-c7c955132e8b",
        provider_request_id: "req_011Ci3doo6vokKohtwEnR5Vu",
        started_at: Some("2026-12-15T14:02:39.598Z"),
        fork_copy_of: None,
        agent_id: Some("a2064ec8d17ac8933"),
    },
    ExpectedRequest {
        fixture: "CL-E31-C",
        message_id: "msg_011Ci3drPVwe3EKpmgW8ocro",
        prompt_id: Some("116d91f8-7102-49d3-aa9a-fb3e6fe439be"),
        api_request_id: "0c0742cd-b2d1-4fd3-98cb-bd3d3474961a",
        provider_request_id: "req_011Ci3drPMWefbve5DgwZepL",
        started_at: Some("2026-12-15T14:03:14.987Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-C",
        message_id: "msg_011Ci3drsAazg3zoZ2tP2Rm1",
        prompt_id: Some("647429a5-30ab-4cda-a55c-c2d71e34669e"),
        api_request_id: "d558446b-bc67-4f8d-b0df-a1c9a9f48401",
        provider_request_id: "req_011Ci3drs58ToNdVcdA5CM7K",
        started_at: Some("2026-12-15T14:03:21.499Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-E-fork",
        message_id: "msg_011Ci3dm1MnmPf8N1wAkZera",
        prompt_id: Some("c9c65e63-6ce6-49a2-858d-24bb1b5ad121"),
        api_request_id: "b71dae9d-471b-49d9-aa5c-d1d5c6d2fdc8",
        provider_request_id: "req_011Ci3dm1G5fn6HRgxUHQwRC",
        started_at: None,
        fork_copy_of: Some("bf9cb259-174f-4970-ba24-7880ff7a0ad2"),
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-E-fork",
        message_id: "msg_011Ci3dm5cGvXAkiJx1xND9E",
        prompt_id: Some("c9c65e63-6ce6-49a2-858d-24bb1b5ad121"),
        api_request_id: "6283e516-9b1f-4083-afcd-bfb0bace1f63",
        provider_request_id: "req_011Ci3dm5WZvNLpUuWM94Ryt",
        started_at: None,
        fork_copy_of: Some("bf9cb259-174f-4970-ba24-7880ff7a0ad2"),
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-E-fork",
        message_id: "msg_011Ci3dm9ecQdg4RFuUSc6kZ",
        prompt_id: Some("c9c65e63-6ce6-49a2-858d-24bb1b5ad121"),
        api_request_id: "bbd0aec4-460d-4a76-b931-7e9261f67c55",
        provider_request_id: "req_011Ci3dm9USsjhMxBn6XtAqs",
        started_at: None,
        fork_copy_of: Some("bf9cb259-174f-4970-ba24-7880ff7a0ad2"),
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-E-fork",
        message_id: "msg_011Ci3dmDivyzQ5foJsqCrLn",
        prompt_id: Some("faabc810-5b19-436c-9105-fbaa7f1d9ce0"),
        api_request_id: "c3722823-85b1-4797-9d12-c4f00b620abc",
        provider_request_id: "req_011Ci3dmDcUtXvraefDpbh1n",
        started_at: None,
        fork_copy_of: Some("bf9cb259-174f-4970-ba24-7880ff7a0ad2"),
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-E-fork",
        message_id: "msg_011Ci3dmHB3X8AkyqDHVMq6t",
        prompt_id: Some("4c27b2dc-8dcd-4298-b7e1-902408d6188f"),
        api_request_id: "d9e2549b-f7d8-4d09-91d3-a1f911df34ec",
        provider_request_id: "req_011Ci3dmH4bYkDBiM7rzvnRX",
        started_at: None,
        fork_copy_of: Some("bf9cb259-174f-4970-ba24-7880ff7a0ad2"),
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-E-fork",
        message_id: "msg_011Ci3dmLi7rxZGR8P7vgdtp",
        prompt_id: Some("387f9f8a-d7eb-4c22-b0d2-da3368e0b6a0"),
        api_request_id: "0df495d0-c375-49f2-8c61-ab88a644b445",
        provider_request_id: "req_011Ci3dmLdAAHHF1JtB9Xunz",
        started_at: None,
        fork_copy_of: Some("bf9cb259-174f-4970-ba24-7880ff7a0ad2"),
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-E-fork",
        message_id: "msg_011Ci3dmS5ae8LstQMBStELN",
        prompt_id: Some("387f9f8a-d7eb-4c22-b0d2-da3368e0b6a0"),
        api_request_id: "e80c6817-1c92-46d0-a9f2-6637ce394a52",
        provider_request_id: "req_011Ci3dmRz7vV2jDGdAkmWmK",
        started_at: None,
        fork_copy_of: Some("bf9cb259-174f-4970-ba24-7880ff7a0ad2"),
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-E-fork",
        message_id: "msg_011Ci3dsmvbciGFqGMB64DoN",
        prompt_id: Some("a3d53c7a-efa7-4eb4-8c3f-6b0858a6e1c9"),
        api_request_id: "a9c9cd15-d16b-4883-9223-67a21197b1ed",
        provider_request_id: "req_011Ci3dsmkgK7BXCKdyVGm5w",
        started_at: None,
        fork_copy_of: Some("bf9cb259-174f-4970-ba24-7880ff7a0ad2"),
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-E-fork",
        message_id: "msg_011Ci3dsvRpLCjyA3a7kxxmY",
        prompt_id: Some("23f0e344-b32b-4a83-b73b-4c486364b3e3"),
        api_request_id: "5df3473a-f4d9-43bd-ba2f-c542099f0157",
        provider_request_id: "req_011Ci3dsvL7VzL8EQicg4nQY",
        started_at: Some("2026-12-15T14:03:35.791Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-I",
        message_id: "msg_011Ci3fLB6i9YVkDgkeFbAGb",
        prompt_id: Some("81696cd9-360f-4b71-b6df-32704f45551c"),
        api_request_id: "15096477-812f-40bb-a9aa-92ec37fe12bd",
        provider_request_id: "req_011Ci3fLAkNgwX7xxzLcSGTJ",
        started_at: Some("2026-12-15T14:22:38.705Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-I",
        message_id: "msg_011Ci3fLFNgcXvKYT8guV415",
        prompt_id: Some("81696cd9-360f-4b71-b6df-32704f45551c"),
        api_request_id: "58f79dfd-b811-43a0-b779-fc743144e578",
        provider_request_id: "req_011Ci3fLFGVGWd7QQiGWdoNk",
        started_at: Some("2026-12-15T14:22:39.795Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E31-I",
        message_id: "msg_011Ci3fLKBPHwHaiQuXtM8Gx",
        prompt_id: Some("81696cd9-360f-4b71-b6df-32704f45551c"),
        api_request_id: "8926e9c8-ba4e-41a5-896d-5febf10481b6",
        provider_request_id: "req_011Ci3fLK5S9jkUAjsn9DC8M",
        started_at: Some("2026-12-15T14:22:40.687Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E36-original",
        message_id: "msg_011Ci3e5fWxkWHEbbz7C2enA",
        prompt_id: Some("609d195a-2df9-4534-920c-077489c06216"),
        api_request_id: "15a4a0be-0fde-4cca-9558-03c4bacfc547",
        provider_request_id: "req_011Ci3e5fAdS7Yw4L3ceWhd4",
        started_at: Some("2026-12-15T14:06:15.028Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E36-original",
        message_id: "msg_011Ci3e5k7HnTwAVyG4qSYsY",
        prompt_id: Some("609d195a-2df9-4534-920c-077489c06216"),
        api_request_id: "fa0cdc2c-509e-4831-985d-59ba53e25857",
        provider_request_id: "req_011Ci3e5jz6rUkm3GvdpviFv",
        started_at: Some("2026-12-15T14:06:16.171Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E36-original",
        message_id: "msg_011Ci3e5pHZif6MU3SmLxug5",
        prompt_id: Some("609d195a-2df9-4534-920c-077489c06216"),
        api_request_id: "2e925945-5307-42f8-a7d1-b1888fc3fa12",
        provider_request_id: "req_011Ci3e5pCMNRgESHaFDQ2Jk",
        started_at: Some("2026-12-15T14:06:17.186Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E36-original",
        message_id: "msg_011Ci3e5t2J35jWcWTrFUH19",
        prompt_id: Some("3add47e9-fe6e-4f62-ab37-fe467558665a"),
        api_request_id: "cb1164e1-a528-42c3-8125-1b5f68203ff6",
        provider_request_id: "req_011Ci3e5su6hJ28ZVhVgdifW",
        started_at: Some("2026-12-15T14:06:18.051Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E36-original",
        message_id: "msg_011Ci3e6nonerrA25RpZErpS",
        prompt_id: Some("0acdc174-5199-44de-9c42-471c4f33fc8f"),
        api_request_id: "98686a9c-d665-4391-bf97-861b9bd1a463",
        provider_request_id: "req_011Ci3e6nf7CJ7Er69UPzU2x",
        started_at: Some("2026-12-15T14:06:30.361Z"),
        fork_copy_of: None,
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E36-fork",
        message_id: "msg_011Ci3e5t2J35jWcWTrFUH19",
        prompt_id: None,
        api_request_id: "cb1164e1-a528-42c3-8125-1b5f68203ff6",
        provider_request_id: "req_011Ci3e5su6hJ28ZVhVgdifW",
        started_at: None,
        fork_copy_of: Some("6d82e3ff-8abb-427b-a1ed-bc5f7a8d2a69"),
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E36-fork",
        message_id: "msg_011Ci3e6nonerrA25RpZErpS",
        prompt_id: Some("0acdc174-5199-44de-9c42-471c4f33fc8f"),
        api_request_id: "98686a9c-d665-4391-bf97-861b9bd1a463",
        provider_request_id: "req_011Ci3e6nf7CJ7Er69UPzU2x",
        started_at: None,
        fork_copy_of: Some("6d82e3ff-8abb-427b-a1ed-bc5f7a8d2a69"),
        agent_id: None,
    },
    ExpectedRequest {
        fixture: "CL-E36-fork",
        message_id: "msg_011Ci3e6vUey5pZ3bCTMH1Mn",
        prompt_id: Some("d09939ff-ad74-4aee-b4cb-7bd758cb2ee0"),
        api_request_id: "ee9754c6-cabc-4497-ba53-a8f1e621b458",
        provider_request_id: "req_011Ci3e6vPhN8XjYYXfXZ4cJ",
        started_at: Some("2026-12-15T14:06:32.154Z"),
        fork_copy_of: None,
        agent_id: None,
    },
];

const ATTRIBUTION_FIXTURES: &[(&str, ClaudeTranscriptKind)] = &[
    ("CL-E31-A", ClaudeTranscriptKind::Main),
    ("CL-E31-B", ClaudeTranscriptKind::Main),
    ("CL-E31-B-subagent", ClaudeTranscriptKind::Subagent),
    ("CL-E31-C", ClaudeTranscriptKind::Main),
    ("CL-E31-E-fork", ClaudeTranscriptKind::Main),
    ("CL-E31-I", ClaudeTranscriptKind::Main),
    ("CL-E36-original", ClaudeTranscriptKind::Main),
    ("CL-E36-fork", ClaudeTranscriptKind::Main),
];

fn requests(bytes: Vec<u8>, kind: ClaudeTranscriptKind) -> Vec<ClaudeTranscriptRequest> {
    read_usage_from(Cursor::new(bytes), kind)
        .expect("in-memory read succeeds")
        .requests
}

fn fixture_requests(fixture: &str) -> Vec<ClaudeTranscriptRequest> {
    let kind = ATTRIBUTION_FIXTURES
        .iter()
        .find(|(name, _)| *name == fixture)
        .map(|(_, kind)| *kind)
        .expect("fixture is listed");
    requests(claude_transcript_fixture(fixture), kind)
}

fn find<'a>(
    requests: &'a [ClaudeTranscriptRequest],
    message_id: &str,
) -> &'a ClaudeTranscriptRequest {
    requests
        .iter()
        .find(|request| request.message_id == message_id)
        .unwrap_or_else(|| panic!("request {message_id} should be read"))
}

type Attribution = Result<BTreeSet<String>, WalkError>;

fn prompt_set(prompt_ids: &[&str]) -> BTreeSet<String> {
    prompt_ids.iter().map(|id| (*id).to_string()).collect()
}

fn rfc3339_ms(timestamp: &str) -> i64 {
    DateTime::parse_from_rfc3339(timestamp)
        .expect("matrix timestamp is RFC 3339")
        .timestamp_millis()
}

#[test]
fn claude_request_attribution_fixtures_match_the_research_correlation_matrix() {
    for (fixture, _) in ATTRIBUTION_FIXTURES {
        let read = fixture_requests(fixture);
        let expected: Vec<&ExpectedRequest> = CORRELATION_MATRIX
            .iter()
            .filter(|expected| expected.fixture == *fixture)
            .collect();
        let read_ids: BTreeSet<&str> = read.iter().map(|r| r.message_id.as_str()).collect();
        let expected_ids: BTreeSet<&str> = expected.iter().map(|e| e.message_id).collect();
        assert_eq!(read_ids, expected_ids, "{fixture}: message set");
        assert_eq!(
            read.len(),
            expected.len(),
            "{fixture}: one request per message"
        );

        for expected in expected {
            let request = find(&read, expected.message_id);
            let context = format!("{fixture} {}", expected.message_id);
            let attribution = match expected.prompt_id {
                Some(prompt_id) => Ok(prompt_set(&[prompt_id])),
                None => Err(WalkError::ChainRoot),
            };
            assert_eq!(request.attribution, attribution, "{context}: attribution");
            assert_eq!(
                request.api_request_id.as_deref(),
                Some(expected.api_request_id),
                "{context}: api_request_id"
            );
            assert_eq!(
                request.provider_request_id.as_deref(),
                Some(expected.provider_request_id),
                "{context}: provider_request_id"
            );
            assert_eq!(
                request.started_at_ms,
                expected.started_at.map(rfc3339_ms),
                "{context}: started_at_ms"
            );
            let origin = match expected.fork_copy_of {
                Some(session) => ClaudeUsageRecordOrigin::ForkCopy {
                    origin_session_id: session.to_string(),
                },
                None => ClaudeUsageRecordOrigin::Native,
            };
            assert_eq!(request.origin, origin, "{context}: origin");
            assert_eq!(
                request.agent_id.as_deref(),
                expected.agent_id,
                "{context}: agent_id"
            );
        }
    }
}

fn prompt_record_line_ends(bytes: &[u8]) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'\n' {
            continue;
        }
        let record: Value = serde_json::from_slice(&bytes[start..index]).expect("fixture line");
        if record["type"] == "user" && record["turnPromptId"].is_string() {
            ends.push(index + 1);
        }
        start = index + 1;
    }
    ends
}

#[test]
fn claude_request_attribution_prefix_rescans_at_prompt_records_equal_the_full_file() {
    for (fixture, kind) in ATTRIBUTION_FIXTURES {
        let bytes = claude_transcript_fixture(fixture);
        let full: BTreeMap<String, ClaudeTranscriptRequest> = requests(bytes.clone(), *kind)
            .into_iter()
            .map(|request| (request.message_id.clone(), request))
            .collect();
        let cuts = prompt_record_line_ends(&bytes);
        if *kind == ClaudeTranscriptKind::Main {
            assert!(!cuts.is_empty(), "{fixture}: has prompt records");
        }
        for cut in cuts {
            for request in requests(bytes[..cut].to_vec(), *kind) {
                assert_eq!(
                    Some(&request),
                    full.get(&request.message_id),
                    "{fixture} cut at byte {cut}"
                );
            }
        }
    }
}

fn prompt(uuid: &str, parent: Option<&str>, prompt_id: &str) -> Value {
    json!({
        "type": "user",
        "uuid": uuid,
        "parentUuid": parent,
        "promptId": prompt_id,
        "turnPromptId": prompt_id,
        "message": {"role": "user", "content": "go"},
    })
}

fn link(uuid: &str, parent: Option<&str>) -> Value {
    json!({"type": "attachment", "uuid": uuid, "parentUuid": parent})
}

fn assistant(uuid: &str, parent: Option<&str>, message_id: &str) -> Value {
    json!({
        "type": "assistant",
        "uuid": uuid,
        "parentUuid": parent,
        "requestId": format!("req-{message_id}"),
        "message": {
            "id": message_id,
            "model": "claude-opus-5-5",
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 2},
        },
    })
}

fn jsonl(records: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for record in records {
        serde_json::to_writer(&mut out, record).expect("record serializes");
        out.push(b'\n');
    }
    out
}

fn chain_of_links(prompt_id: &str, links: usize) -> Vec<Value> {
    let mut records = vec![prompt("link-0", None, prompt_id)];
    for index in 1..=links {
        records.push(link(
            &format!("link-{index}"),
            Some(&format!("link-{}", index - 1)),
        ));
    }
    records.push(assistant("a", Some(&format!("link-{links}")), "msg_1"));
    records
}

struct WalkCase {
    name: &'static str,
    records: Vec<Value>,
    expected: Vec<(&'static str, Attribution)>,
}

fn walk_case(
    name: &'static str,
    records: Vec<Value>,
    expected: Vec<(&'static str, Attribution)>,
) -> WalkCase {
    WalkCase {
        name,
        records,
        expected,
    }
}

fn single_record_walk_cases() -> Vec<WalkCase> {
    let mut decoy = link("d", Some("p"));
    decoy["turnPromptId"] = json!("decoy-prompt");

    let mut oversized = link("big", Some("p"));
    oversized["pad"] = json!("x".repeat(CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES));

    vec![
        walk_case(
            "missing parent",
            vec![
                prompt("p", None, "prompt-1"),
                assistant("a", Some("not-in-transcript"), "msg_1"),
            ],
            vec![("msg_1", Err(WalkError::MissingParent))],
        ),
        walk_case(
            "oversized chain record ends in a missing parent",
            vec![
                prompt("p", None, "prompt-1"),
                oversized,
                assistant("a", Some("big"), "msg_1"),
            ],
            vec![("msg_1", Err(WalkError::MissingParent))],
        ),
        walk_case(
            "cycle",
            vec![
                link("x", Some("y")),
                link("y", Some("x")),
                assistant("a", Some("x"), "msg_1"),
            ],
            vec![("msg_1", Err(WalkError::Cycle))],
        ),
        walk_case(
            "root without a prompt record is a chain root",
            vec![
                json!({"type": "user", "uuid": "u", "parentUuid": null, "promptId": "prompt-1", "isSidechain": false}),
                assistant("a", Some("u"), "msg_1"),
                assistant("b", None, "msg_2"),
            ],
            vec![
                ("msg_1", Err(WalkError::ChainRoot)),
                ("msg_2", Err(WalkError::ChainRoot)),
            ],
        ),
        walk_case(
            "walk bound is inclusive",
            chain_of_links("prompt-1", CLAUDE_TURN_WALK_MAX_STEPS - 1),
            vec![("msg_1", Ok(prompt_set(&["prompt-1"])))],
        ),
        walk_case(
            "walk bound exceeded",
            chain_of_links("prompt-1", CLAUDE_TURN_WALK_MAX_STEPS),
            vec![("msg_1", Err(WalkError::BoundExceeded))],
        ),
        walk_case(
            "turnPromptId counts only on user records",
            vec![
                prompt("p", None, "prompt-1"),
                decoy,
                assistant("a", Some("d"), "msg_1"),
            ],
            vec![("msg_1", Ok(prompt_set(&["prompt-1"])))],
        ),
        walk_case(
            "nearest prompt record wins over earlier ones",
            vec![
                prompt("p1", None, "prompt-1"),
                link("t", Some("p1")),
                prompt("p2", Some("t"), "prompt-2"),
                assistant("a", Some("p2"), "msg_1"),
            ],
            vec![("msg_1", Ok(prompt_set(&["prompt-2"])))],
        ),
    ]
}

fn one_message_walk_cases() -> Vec<WalkCase> {
    vec![
        walk_case(
            "records of one message resolving to two prompts keep both",
            vec![
                prompt("p1", None, "prompt-1"),
                prompt("p2", None, "prompt-2"),
                assistant("a1", Some("p1"), "msg_1"),
                assistant("a2", Some("p2"), "msg_1"),
            ],
            vec![("msg_1", Ok(prompt_set(&["prompt-1", "prompt-2"])))],
        ),
        walk_case(
            "one unresolved record of a message fails the message",
            vec![
                prompt("p1", None, "prompt-1"),
                assistant("a1", Some("p1"), "msg_1"),
                assistant("a2", Some("gone"), "msg_1"),
            ],
            vec![("msg_1", Err(WalkError::MissingParent))],
        ),
        walk_case(
            "first failure wins: cycle then missing parent",
            vec![
                link("x", Some("y")),
                link("y", Some("x")),
                assistant("a1", Some("x"), "msg_1"),
                assistant("a2", Some("gone"), "msg_1"),
            ],
            vec![("msg_1", Err(WalkError::Cycle))],
        ),
        walk_case(
            "first failure wins: missing parent then cycle",
            vec![
                link("x", Some("y")),
                link("y", Some("x")),
                assistant("a1", Some("gone"), "msg_1"),
                assistant("a2", Some("x"), "msg_1"),
            ],
            vec![("msg_1", Err(WalkError::MissingParent))],
        ),
    ]
}

#[test]
fn claude_request_attribution_synthetic_walk_cases() {
    for case in single_record_walk_cases()
        .into_iter()
        .chain(one_message_walk_cases())
    {
        let read = requests(jsonl(&case.records), ClaudeTranscriptKind::Main);
        let actual: Vec<(&str, Attribution)> = read
            .iter()
            .map(|request| (request.message_id.as_str(), request.attribution.clone()))
            .collect();
        assert_eq!(actual, case.expected, "{}", case.name);
    }
}

#[test]
fn claude_request_attribution_requests_keep_first_seen_order() {
    let first_seen = [
        "msg_k", "msg_c", "msg_x", "msg_a", "msg_q", "msg_e", "msg_z", "msg_b",
    ];
    let mut records = vec![prompt("p", None, "prompt-1")];
    for (index, message_id) in first_seen.iter().enumerate() {
        records.push(assistant(&format!("a{index}"), Some("p"), message_id));
    }
    for (index, message_id) in first_seen.iter().rev().enumerate() {
        records.push(assistant(&format!("r{index}"), Some("p"), message_id));
    }
    let read = requests(jsonl(&records), ClaudeTranscriptKind::Main);
    let order: Vec<&str> = read.iter().map(|r| r.message_id.as_str()).collect();
    assert_eq!(order, first_seen);
}

#[test]
fn claude_request_attribution_native_timing_comes_from_the_referenced_api_request() {
    let mut linked = assistant("a", Some("p"), "msg_1");
    linked["requestRef"] = json!("api-1");
    linked["timestamp"] = json!("2026-12-15T14:00:09.000Z");
    let mut unlinked = assistant("b", Some("p"), "msg_2");
    unlinked["requestRef"] = json!("api-absent");
    let mut invalid = assistant("c", Some("p"), "msg_3");
    invalid["requestRef"] = json!("api-2");
    let records = [
        prompt("p", None, "prompt-1"),
        json!({"type": "api-request", "id": "api-1", "timestamp": "2026-12-15T14:00:01.500Z"}),
        json!({"type": "api-request", "id": "api-2", "timestamp": "not a time"}),
        linked,
        unlinked,
        invalid,
    ];
    let read = requests(jsonl(&records), ClaudeTranscriptKind::Main);
    let linked = find(&read, "msg_1");
    assert_eq!(linked.api_request_id.as_deref(), Some("api-1"));
    assert_eq!(linked.provider_request_id.as_deref(), Some("req-msg_1"));
    assert_eq!(
        linked.started_at_ms,
        Some(rfc3339_ms("2026-12-15T14:00:01.500Z"))
    );
    let unlinked = find(&read, "msg_2");
    assert_eq!(unlinked.api_request_id.as_deref(), Some("api-absent"));
    assert_eq!(unlinked.started_at_ms, None);
    let invalid = find(&read, "msg_3");
    assert_eq!(invalid.api_request_id.as_deref(), Some("api-2"));
    assert_eq!(invalid.started_at_ms, None);
}

#[test]
fn claude_request_attribution_malformed_metadata_keeps_usage_capture() {
    const FIELDS: &[&str] = &[
        "id",
        "uuid",
        "parentUuid",
        "isSidechain",
        "promptId",
        "turnPromptId",
        "requestRef",
    ];
    let mut assistant_record = assistant("a", Some("p"), "msg_1");
    assistant_record["requestRef"] = json!("api-1");
    assistant_record["isSidechain"] = json!(false);
    assistant_record["timestamp"] = json!("2026-12-15T14:00:09.000Z");
    let records = [
        prompt("p", None, "prompt-1"),
        json!({"type": "api-request", "id": "api-1", "timestamp": "2026-12-15T14:00:01.500Z"}),
        assistant_record,
    ];
    let read = |records: &[Value]| {
        read_usage_from(Cursor::new(jsonl(records)), ClaudeTranscriptKind::Main)
            .expect("in-memory read succeeds")
    };

    for target in 0..records.len() {
        for field in FIELDS {
            let mut without_field = records.clone();
            without_field[target]
                .as_object_mut()
                .expect("record is an object")
                .remove(*field);
            let expected = read(&without_field);
            assert_eq!(expected.snapshots.len(), 1);
            assert_eq!(expected.invocation_times.len(), 1);
            assert_eq!(expected.requests.len(), 1);

            for malformed in [json!(7), json!({"unexpected": true}), json!(["unexpected"])] {
                let mut with_malformed = records.clone();
                with_malformed[target][*field] = malformed.clone();
                assert_eq!(
                    read(&with_malformed),
                    expected,
                    "record {target}, {field} = {malformed}"
                );
            }
        }
    }
}

const MEMOIZED_WALK_SEEDS: u64 = 500;

fn chain_index(records: &[Value]) -> TranscriptChainIndex {
    let mut index = TranscriptChainIndex::default();
    for record in records {
        let parsed: UsageTranscriptRecord =
            serde_json::from_value(record.clone()).expect("record parses");
        index.observe(&parsed);
    }
    index
}

fn random_chain_record(rng: &mut StdRng, position: usize, nodes: usize) -> Value {
    let uuid = format!("n{position}");
    let parent = match rng.gen_range(0..10) {
        0 => None,
        1 => Some(format!("gone-{position}")),
        2 | 3 => Some(format!("n{}", rng.gen_range(0..nodes))),
        _ if position > 0 => Some(format!("n{}", position - 1)),
        _ => None,
    };
    match rng.gen_range(0..10) {
        0 => prompt(&uuid, parent.as_deref(), &format!("p{position}")),
        1 => json!({
            "type": "assistant",
            "uuid": uuid,
            "parentUuid": parent,
            "turnPromptId": format!("not-a-prompt-{position}"),
        }),
        2 => json!({
            "type": "attachment",
            "uuid": uuid,
            "parentUuid": parent,
            "isSidechain": true,
            "promptId": format!("s{position}"),
        }),
        3 => json!({"type": "attachment", "uuid": uuid, "parentUuid": parent, "isSidechain": true}),
        _ => link(&uuid, parent.as_deref()),
    }
}

fn parent_chain(
    parents: &HashMap<String, Option<String>>,
    start: Option<&str>,
    limit: usize,
) -> Vec<String> {
    let mut chain = Vec::new();
    let mut cursor = start.map(str::to_owned);
    while let Some(uuid) = cursor {
        if chain.len() == limit {
            break;
        }
        cursor = parents.get(&uuid).cloned().flatten();
        chain.push(uuid);
    }
    chain
}

fn walk_outcome(result: &Result<String, WalkError>) -> String {
    match result {
        Ok(_) => "Ok".to_owned(),
        Err(error) => format!("{error:?}"),
    }
}

#[test]
fn claude_request_attribution_memoized_walk_matches_reference() {
    let mut outcomes: BTreeMap<String, usize> = BTreeMap::new();
    for seed in 0..MEMOIZED_WALK_SEEDS {
        let mut rng = StdRng::seed_from_u64(seed);
        let nodes = rng.gen_range(1..=30);
        let records: Vec<Value> = (0..nodes)
            .map(|position| random_chain_record(&mut rng, position, nodes))
            .collect();
        let index = chain_index(&records);
        let parents: HashMap<String, Option<String>> = records
            .iter()
            .map(|record| {
                (
                    record["uuid"].as_str().expect("uuid").to_owned(),
                    record["parentUuid"].as_str().map(str::to_owned),
                )
            })
            .collect();
        let max_steps = rng.gen_range(1..=12);

        let mut starts: Vec<Option<String>> = (0..nodes)
            .flat_map(|position| {
                let uuid = format!("n{position}");
                [Some(uuid.clone()), Some(uuid)]
            })
            .collect();
        starts.push(Some("gone".to_owned()));
        starts.push(None);
        starts.shuffle(&mut rng);

        let mut memo = TurnWalkMemo::new();
        for start in &starts {
            let reaches_memo = parent_chain(&parents, start.as_deref(), max_steps + 1)
                .iter()
                .any(|uuid| memo.contains_key(uuid.as_str()));
            let expected = index.resolve_turn_unmemoized(start.as_deref(), max_steps);
            let actual = index.resolve_turn(start.as_deref(), &mut memo, max_steps);
            assert_eq!(
                actual, expected,
                "seed {seed}, start {start:?}, max_steps {max_steps}"
            );
            let source = if reaches_memo { "memo" } else { "walk" };
            *outcomes
                .entry(format!("{source} {}", walk_outcome(&actual)))
                .or_default() += 1;
        }
    }
    for outcome in [
        "walk Ok",
        "memo Ok",
        "memo BoundExceeded",
        "walk BoundExceeded",
        "walk MissingParent",
        "walk Cycle",
        "walk ChainRoot",
    ] {
        assert!(
            outcomes.get(outcome).copied().unwrap_or(0) > 0,
            "no `{outcome}` walk in {outcomes:?}"
        );
    }
}

#[test]
fn claude_request_attribution_memoized_walk_keeps_the_step_limit() {
    let mut records = vec![prompt("node-0", None, "prompt-limit")];
    for position in 1..=CLAUDE_TURN_WALK_MAX_STEPS {
        records.push(link(
            &format!("node-{position}"),
            Some(&format!("node-{}", position - 1)),
        ));
    }
    let index = chain_index(&records);
    let last_in_bound = format!("node-{}", CLAUDE_TURN_WALK_MAX_STEPS - 1);
    let first_over_bound = format!("node-{CLAUDE_TURN_WALK_MAX_STEPS}");
    let middle = format!("node-{}", CLAUDE_TURN_WALK_MAX_STEPS / 2);
    let in_bound = Ok("prompt-limit".to_owned());
    let over_bound = Err(WalkError::BoundExceeded);

    let walk_order: [(&str, &[&str]); 4] = [
        ("cold", &[]),
        ("middle suffix memoized", &[middle.as_str()]),
        ("full in-bound chain memoized", &[last_in_bound.as_str()]),
        ("over-bound walk first", &[first_over_bound.as_str()]),
    ];
    for (name, warm_up) in walk_order {
        let mut memo = TurnWalkMemo::new();
        for start in warm_up {
            let _ = index.resolve_turn(Some(start), &mut memo, CLAUDE_TURN_WALK_MAX_STEPS);
        }
        assert_eq!(
            index.resolve_turn(
                Some(&first_over_bound),
                &mut memo,
                CLAUDE_TURN_WALK_MAX_STEPS
            ),
            over_bound,
            "{name}: one record past the limit"
        );
        assert_eq!(
            index.resolve_turn(Some(&last_in_bound), &mut memo, CLAUDE_TURN_WALK_MAX_STEPS),
            in_bound,
            "{name}: chain of exactly the limit"
        );
        assert_eq!(
            index.resolve_turn(
                Some(&first_over_bound),
                &mut memo,
                CLAUDE_TURN_WALK_MAX_STEPS
            ),
            over_bound,
            "{name}: one record past the limit after the in-bound chain is memoized"
        );
    }

    let mut memo = TurnWalkMemo::new();
    assert_eq!(
        index.resolve_turn(
            Some(&first_over_bound),
            &mut memo,
            CLAUDE_TURN_WALK_MAX_STEPS
        ),
        over_bound
    );
    assert!(memo.is_empty(), "a failed walk memoizes nothing");
}
