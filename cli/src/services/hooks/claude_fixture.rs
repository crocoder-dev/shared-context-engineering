use std::fs;
use std::path::PathBuf;

use serde_json::Value;

pub(crate) const CLAUDE_FIXTURE_VERSION: &str = "2.1.337";

fn fixture_version_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/services/hooks/fixtures/claude")
        .join(CLAUDE_FIXTURE_VERSION)
}

pub(crate) fn claude_fixture(name: &str) -> Value {
    let path = fixture_version_root().join(format!("{name}.json"));
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "Claude fixture {} should be readable: {error}",
            path.display()
        )
    });
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("Claude fixture {} should be JSON: {error}", path.display()))
}

pub(crate) const CLAUDE_TRANSCRIPT_FIXTURE_VERSION: &str = "2.1.346";

pub(crate) fn claude_transcript_fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/services/hooks/fixtures/claude")
        .join(CLAUDE_TRANSCRIPT_FIXTURE_VERSION)
        .join(format!("transcript-{name}.jsonl"))
}

pub(crate) fn claude_transcript_fixture(name: &str) -> Vec<u8> {
    let path = claude_transcript_fixture_path(name);
    fs::read(&path).unwrap_or_else(|error| {
        panic!(
            "Claude transcript fixture {} should be readable: {error}",
            path.display()
        )
    })
}

pub(crate) fn claude_fixture_names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(fixture_version_root())
        .expect("Claude fixture directory should exist")
        .map(|entry| {
            entry
                .expect("Claude fixture entry should be readable")
                .path()
        })
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| {
            path.file_stem()
                .expect("Claude fixture should have a file stem")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::{claude_fixture, claude_fixture_names};

    const VALIDATED_EVENTS: &[&str] = &[
        "ConfigChange",
        "CwdChanged",
        "Notification",
        "PermissionRequest",
        "PostCompact",
        "PostModelSwitch",
        "PostToolBatch",
        "PostToolUse",
        "PostToolUseFailure",
        "PreCompact",
        "PreModelSwitch",
        "PreSkillShellCommand",
        "PreToolUse",
        "SessionEnd",
        "SessionStart",
        "Setup",
        "Stop",
        "SubagentStart",
        "SubagentStop",
        "TaskCompleted",
        "TaskCreated",
        "UserPromptExpansion",
        "UserPromptSubmit",
    ];

    fn event_of(name: &str) -> &str {
        name.split_once('-').map_or(name, |(event, _)| event)
    }

    #[test]
    fn claude_fixture_hook_event_name_matches_file_name() {
        for name in claude_fixture_names() {
            let payload = claude_fixture(&name);
            assert_eq!(
                payload["hook_event_name"].as_str(),
                Some(event_of(&name)),
                "fixture {name}"
            );
            assert!(
                payload["session_id"].is_string(),
                "fixture {name} lacks session_id"
            );
        }
    }

    #[test]
    fn claude_fixture_covers_every_validated_event() {
        let names = claude_fixture_names();
        let missing: Vec<&str> = VALIDATED_EVENTS
            .iter()
            .copied()
            .filter(|event| !names.iter().any(|name| event_of(name) == *event))
            .collect();
        assert!(missing.is_empty(), "missing Claude fixtures: {missing:?}");
        let unexpected: Vec<&String> = names
            .iter()
            .filter(|name| !VALIDATED_EVENTS.contains(&event_of(name)))
            .collect();
        assert!(
            unexpected.is_empty(),
            "unexpected Claude fixtures: {unexpected:?}"
        );
    }

    #[test]
    fn claude_fixture_paths_are_redacted() {
        for name in claude_fixture_names() {
            let text = claude_fixture(&name).to_string();
            for home in text
                .match_indices("/home/")
                .map(|(index, _)| &text[index..])
            {
                assert!(
                    home.starts_with("/home/user/"),
                    "fixture {name} leaks a home path"
                );
            }
            assert!(
                !text.contains("/tmp/claude-"),
                "fixture {name} leaks a scratch path"
            );
        }
    }

    #[test]
    fn claude_fixture_resumed_subagent_completions_share_agent_id_without_completion_id() {
        let completions: Vec<_> = (1..=3)
            .map(|index| claude_fixture(&format!("SubagentStop-resumed-{index}")))
            .collect();
        let agent_id = completions[0]["agent_id"].as_str().expect("agent_id");
        let messages: Vec<&str> = completions
            .iter()
            .map(|payload| {
                assert_eq!(payload["agent_id"].as_str(), Some(agent_id));
                payload["last_assistant_message"].as_str().expect("message")
            })
            .collect();
        assert_eq!(messages, ["ONE", "TWO", "THREE"]);
        for payload in &completions {
            let mut keys: Vec<&str> = payload
                .as_object()
                .expect("object")
                .keys()
                .map(String::as_str)
                .collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                [
                    "agent_id",
                    "agent_transcript_path",
                    "agent_type",
                    "background_tasks",
                    "cwd",
                    "effort",
                    "hook_event_name",
                    "last_assistant_message",
                    "permission_mode",
                    "prompt_id",
                    "session_crons",
                    "session_id",
                    "stop_hook_active",
                    "transcript_path",
                ]
            );
        }
    }
}
