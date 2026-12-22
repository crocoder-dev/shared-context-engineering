use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{json, Value};

const TRAILER: &str = "Co-authored-by: SCE <sce@crocoder.dev>";
const CONFIG: &str = r#"{
  "policies": {
    "attribution_hooks": { "enabled": true },
    "bash": {
      "custom": [
        {
          "id": "blocked-tool",
          "match": { "argv_prefix": ["blocked-tool"] },
          "message": "blocked-tool is not allowed here."
        }
      ]
    }
  }
}"#;

struct Sandbox {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    work: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let work = root.join("work");
        let hooks = root.join("hooks");
        for path in [&home, &work.join(".sce"), &hooks] {
            std::fs::create_dir_all(path).unwrap();
        }
        let hook = hooks.join("commit-msg");
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\nexec '{}' hooks commit-msg \"$1\"\n",
                env!("CARGO_BIN_EXE_sce")
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let sandbox = Self {
            _dir: dir,
            root,
            home,
            work,
        };
        sandbox.git(&["init", "-q", "-b", "main"]);
        sandbox.git(&["config", "user.name", "Developer"]);
        sandbox.git(&["config", "user.email", "dev@example.invalid"]);
        sandbox.git(&["config", "commit.gpgsign", "false"]);
        sandbox.git(&[
            "remote",
            "add",
            "origin",
            "https://example.invalid/team/repo.git",
        ]);
        stdout_of(
            &sandbox
                .command(env!("CARGO_BIN_EXE_sce"))
                .args(["setup", "--hooks"])
                .output()
                .unwrap(),
        );
        sandbox.git(&["config", "core.hooksPath", "/dev/null"]);
        std::fs::write(sandbox.work.join(".sce/config.json"), CONFIG).unwrap();
        std::fs::write(sandbox.work.join("base.txt"), "base\n").unwrap();
        sandbox.git(&["add", "-A"]);
        sandbox.git(&["commit", "-q", "-m", "base"]);
        sandbox.git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
        sandbox
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.work)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join("config"))
            .env("XDG_STATE_HOME", self.home.join("state"))
            .env("XDG_DATA_HOME", self.home.join("data"))
            .env("XDG_CACHE_HOME", self.home.join("cache"))
            .env("CLAUDE_PROJECT_DIR", &self.work)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("NO_COLOR", "1");
        command
    }

    fn git(&self, args: &[&str]) -> String {
        stdout_of(&self.command("git").args(args).output().unwrap())
    }

    fn claude(&self, payload: &Value) -> String {
        let mut child = self
            .command(env!("CARGO_BIN_EXE_sce"))
            .args(["hooks", "claude-mutation-scope"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        stdout_of(&child.wait_with_output().unwrap())
    }

    fn pre_bash(&self, session: &str, call: &str, command: &str) -> String {
        self.claude(&self.bash_event("PreToolUse", session, call, command))
    }

    fn post_bash(&self, session: &str, call: &str) {
        assert_eq!(
            self.claude(&self.bash_event("PostToolUse", session, call, "true")),
            ""
        );
    }

    fn bash_event(&self, event: &str, session: &str, call: &str, command: &str) -> Value {
        json!({
            "hook_event_name": event,
            "session_id": session,
            "cwd": self.work,
            "tool_name": "Bash",
            "tool_use_id": call,
            "tool_input": { "command": command },
        })
    }

    fn session_event(&self, event: &str, session: &str) {
        self.claude(&json!({
            "hook_event_name": event,
            "session_id": session,
            "cwd": self.work,
        }));
    }

    fn write(&self, name: &str) {
        std::fs::write(self.work.join(name), format!("{name}\n")).unwrap();
    }

    fn ai_bash_edit(&self, session: &str, call: &str, name: &str) {
        assert_eq!(self.pre_bash(session, call, "make-edit"), "");
        self.write(name);
        self.post_bash(session, call);
    }

    fn commit_has_trailer(&self, name: &str) -> bool {
        self.git(&["add", name]);
        self.git(&["commit", "-q", "-m", name]);
        self.git(&["log", "-1", "--format=%B"]).contains(TRAILER)
    }

    fn adapter_state(&self) -> PathBuf {
        self.work.join(".git/sce/claude-mutation-scope-state.json")
    }

    /// Leaves the fence armed, as a hook killed in the middle of a boundary does.
    fn arm_interrupted_boundary_fence(&self) {
        std::fs::write(self.work.join(".git/sce/mutation-cursor-tainted"), "").unwrap();
    }

    fn doctor(&self, extra: &[&str]) -> Value {
        let output = self
            .command(env!("CARGO_BIN_EXE_sce"))
            .args(["doctor", "--format", "json"])
            .args(extra)
            .output()
            .unwrap();
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "doctor printed no JSON ({error}): {}",
                String::from_utf8_lossy(&output.stderr)
            )
        })
    }
}

fn stdout_of(output: &Output) -> String {
    assert!(
        output.status.success(),
        "command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn orphan_problems(report: &Value) -> Vec<&Value> {
    report["problems"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|problem| problem["kind"] == "mutation_scope_orphaned")
        .collect()
}

fn attempt_count(state: &Path) -> usize {
    let state: Value = serde_json::from_slice(&std::fs::read(state).unwrap()).unwrap();
    state["attempts"].as_array().unwrap().len()
}

#[test]
fn bash_only_ai_edit_receives_the_commit_trailer() {
    let sandbox = Sandbox::new();
    sandbox.ai_bash_edit("s1", "t1", "ai.txt");
    assert!(sandbox.commit_has_trailer("ai.txt"));
}

#[test]
fn genuinely_concurrent_sessions_still_withhold_the_trailer() {
    let sandbox = Sandbox::new();
    assert_eq!(sandbox.pre_bash("other", "t0", "long-running"), "");
    sandbox.ai_bash_edit("s1", "t1", "ai.txt");
    assert!(!sandbox.commit_has_trailer("ai.txt"));
}

#[test]
fn edit_made_outside_any_tool_call_receives_no_trailer() {
    let sandbox = Sandbox::new();
    sandbox.ai_bash_edit("s1", "t1", "ai.txt");
    sandbox.write("human.txt");
    assert!(!sandbox.commit_has_trailer("human.txt"));
}

#[test]
fn policy_blocked_bash_leaves_no_scope_and_later_edits_keep_the_trailer() {
    let sandbox = Sandbox::new();
    let response = sandbox.pre_bash("s1", "blocked", "blocked-tool --flag");
    let decision: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(decision["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        decision["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("blocked-tool is not allowed here."),
        "{response}"
    );
    assert!(!sandbox.adapter_state().exists());

    sandbox.ai_bash_edit("s1", "t1", "ai.txt");
    assert!(sandbox.commit_has_trailer("ai.txt"));
}

#[test]
fn rejected_call_with_an_interrupted_hook_does_not_contend_with_later_edits() {
    for terminal_event in ["UserPromptSubmit", "SessionEnd"] {
        let sandbox = Sandbox::new();
        assert_eq!(sandbox.pre_bash("s1", "rejected", "make-edit"), "");
        sandbox.arm_interrupted_boundary_fence();

        sandbox.session_event(terminal_event, "s1");
        assert_eq!(attempt_count(&sandbox.adapter_state()), 0);
        assert!(orphan_problems(&sandbox.doctor(&[])).is_empty());

        sandbox.ai_bash_edit("s2", "t1", "ai.txt");
        assert!(
            sandbox.commit_has_trailer("ai.txt"),
            "after {terminal_event}"
        );
    }
}

#[test]
fn doctor_reports_and_abandons_only_orphaned_scopes() {
    let sandbox = Sandbox::new();
    assert_eq!(sandbox.pre_bash("s1", "lost", "make-edit"), "");
    assert!(orphan_problems(&sandbox.doctor(&[])).is_empty());
    assert!(sandbox.doctor(&["--fix"])["fix_results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|result| !result["detail"].as_str().unwrap().contains("orphaned")));
    assert_eq!(attempt_count(&sandbox.adapter_state()), 1);

    std::fs::remove_file(sandbox.adapter_state()).unwrap();
    let report = sandbox.doctor(&[]);
    let orphans = orphan_problems(&report);
    assert_eq!(orphans.len(), 1, "{report:#}");
    assert_eq!(orphans[0]["fixability"], "auto_fixable");
    assert_eq!(orphans[0]["severity"], "warning");
    assert!(orphans[0]["summary"]
        .as_str()
        .unwrap()
        .contains("cc-tool-v1|"));
    assert_eq!(
        orphan_problems(&sandbox.doctor(&[])).len(),
        1,
        "diagnosis must not repair"
    );

    let fixed = sandbox.doctor(&["--fix"]);
    assert!(orphan_problems(&fixed).is_empty(), "{fixed:#}");
    assert!(fixed["fix_results"]
        .as_array()
        .unwrap()
        .iter()
        .any(|result| result["outcome"] == "fixed"
            && result["detail"]
                .as_str()
                .unwrap()
                .contains("orphaned mutation scope")));
}

#[test]
fn next_tracked_call_reconciles_an_orphan_before_it_can_contend() {
    let sandbox = Sandbox::new();
    assert_eq!(sandbox.pre_bash("dead", "lost", "make-edit"), "");
    std::fs::remove_file(sandbox.adapter_state()).unwrap();

    sandbox.ai_bash_edit("s2", "t1", "ai.txt");
    assert!(orphan_problems(&sandbox.doctor(&[])).is_empty());
    assert!(sandbox.commit_has_trailer("ai.txt"));
}
