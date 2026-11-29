#![allow(
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::fs;

use super::observe::HookEvent;
use super::otlp::{Attributes, ALLOWED_ATTRIBUTE_KEYS};
use super::test_support::*;

const OPUS: &str = "claude-opus-4-5";
const PROMPT_SENTINEL: &str = "SENTINEL_PROMPT_9f3a";
const RESPONSE_SENTINEL: &str = "SENTINEL_RESPONSE_7c1d";

fn all_bytes(dir: &std::path::Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    for entry in fs::read_dir(dir).expect("dir").flatten() {
        if entry.path().is_dir() {
            bytes.extend(all_bytes(&entry.path()));
        } else {
            bytes.extend(fs::read(entry.path()).expect("file"));
        }
    }
    bytes
}

#[test]
fn exports_and_state_contain_no_conversation_or_path_content() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.append_main(&user_line(11, "p1", PROMPT_SENTINEL));
    h.append_main(&assistant_line(&Call {
        second: 12,
        request_id: "r1",
        model: OPUS,
        usage: full_usage(5, 5, 5, 5),
        text: RESPONSE_SENTINEL,
    }));
    h.observe(&tool_start("t1", "Bash", None), 12);
    let mid_state = all_bytes(&h.store.session_dir(SESSION).expect("dir"));
    h.observe(&tool_end("t1", "Bash", None, false), 13);
    let observation = h.observe(&HookEvent::Stop, 14);

    let exported = format!("{observation:?}");
    let path_fragment = h.dir.path().to_string_lossy().to_string();
    let final_state = all_bytes(&h.store.session_dir(SESSION).expect("dir"));
    for (label, haystack) in [
        ("export", exported.as_bytes()),
        ("state before completion", mid_state.as_slice()),
        ("state after completion", final_state.as_slice()),
    ] {
        let text = String::from_utf8_lossy(haystack);
        for sentinel in [
            PROMPT_SENTINEL,
            RESPONSE_SENTINEL,
            path_fragment.as_str(),
            "transcript",
        ] {
            assert!(!text.contains(sentinel), "{label} leaked {sentinel}");
        }
    }
}

#[test]
fn every_exported_attribute_key_is_allowlisted() {
    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.observe(&tool_start("t1", "mcp__srv__tool", None), 11);
    h.observe(&tool_end("t1", "mcp__srv__tool", None, true), 12);
    h.append_main(&simple_call(13, "r1", OPUS, (1, 1, 1, 1)));
    let o = h.observe(&HookEvent::Stop, 14);

    for span in spans(o.traces.as_ref().expect("traces")) {
        for kv in span.attributes {
            assert!(
                ALLOWED_ATTRIBUTE_KEYS.contains(&kv.key.as_str()),
                "{}",
                kv.key
            );
        }
    }
    for point in points(o.metrics.as_ref().expect("metrics")) {
        for kv in point.attributes {
            assert!(
                ALLOWED_ATTRIBUTE_KEYS.contains(&kv.key.as_str()),
                "{}",
                kv.key
            );
        }
    }
}

#[test]
fn the_attribute_builder_drops_keys_outside_the_allowlist() {
    let attributes = Attributes::default()
        .string("user.email", "x")
        .string("session.id", "s");
    let spec = super::otlp::SpanSpec {
        name: "n".to_string(),
        trace_id: [1; 16],
        span_id: [1; 8],
        parent_span_id: None,
        start_ns: 1,
        end_ns: 2,
        outcome: super::otlp::SpanOutcome::Unset,
        kind: opentelemetry_proto::tonic::trace::v1::span::SpanKind::Internal,
        attributes,
    };
    let request = super::otlp::build_trace_request(vec![spec]).expect("request");
    let keys: Vec<String> = spans(&request)[0]
        .attributes
        .iter()
        .map(|kv| kv.key.clone())
        .collect();
    assert_eq!(keys, ["session.id"]);
}

#[cfg(unix)]
#[test]
fn state_directories_are_private_and_files_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;

    let h = Harness::new();
    h.observe(&HookEvent::UserPromptSubmit, 10);
    h.observe(&tool_start("t1", "Bash", None), 11);

    let mode =
        |path: &std::path::Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
    let session = h.store.session_dir(SESSION).expect("dir");
    assert_eq!(mode(session.parent().expect("namespace dir")), 0o700);
    assert_eq!(mode(&session), 0o700);
    assert_eq!(mode(&session.join("state.json")), 0o600);
    assert_eq!(mode(&session.join("lock")), 0o600);
}
