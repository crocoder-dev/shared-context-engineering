use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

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
        self.hook("claude-mutation-scope", payload)
    }

    fn hook(&self, route: &str, payload: &Value) -> String {
        let mut child = self
            .command(env!("CARGO_BIN_EXE_sce"))
            .args(["hooks", route])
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

#[derive(Clone, Copy, Debug)]
enum Harness {
    Claude,
    Codex,
    OpenCode,
    Pi,
}

const HARNESSES: [Harness; 4] = [
    Harness::Claude,
    Harness::Codex,
    Harness::OpenCode,
    Harness::Pi,
];

impl Harness {
    fn route(self) -> &'static str {
        match self {
            Self::Claude => "claude-mutation-scope",
            Self::Codex => "codex-mutation-scope",
            Self::OpenCode => "opencode-mutation-scope",
            Self::Pi => "pi-mutation-scope",
        }
    }

    fn records_its_process(self) -> bool {
        matches!(self, Self::OpenCode | Self::Pi)
    }

    fn event(self, sandbox: &Sandbox, name: &str, session: &str) -> Value {
        let call = format!("{session}-call");
        match self {
            Self::Claude => sandbox.bash_event(name, session, &call, "make-edit"),
            Self::Codex => {
                let mut event = sandbox.bash_event(name, session, &call, "make-edit");
                event["turn_id"] = json!(format!("{session}-turn"));
                event["model"] = json!("test-model");
                event
            }
            Self::OpenCode => json!({
                "hook_event_name": name,
                "session_id": session,
                "call_id": call,
                "cwd": sandbox.work,
                "tool_name": "bash",
            }),
            Self::Pi => json!({
                "hook_event_name": name,
                "session_id": session,
                "tool_call_id": call,
                "cwd": sandbox.work,
                "tool_name": "bash",
            }),
        }
    }

    fn start_event(self, sandbox: &Sandbox, session: &str) -> Value {
        match self {
            Self::Claude | Self::Codex => self.event(sandbox, "PreToolUse", session),
            Self::OpenCode => {
                let mut event = self.event(sandbox, "ShellEnv", session);
                event.as_object_mut().unwrap().remove("tool_name");
                event
            }
            Self::Pi => self.event(sandbox, "ToolCall", session),
        }
    }

    fn start(self, sandbox: &Sandbox, session: &str) {
        assert_eq!(
            sandbox.hook(self.route(), &self.start_event(sandbox, session)),
            "",
            "{self:?} denied the tool call"
        );
    }

    fn finish(self, sandbox: &Sandbox, session: &str) {
        let events: &[&str] = match self {
            Self::Claude | Self::Codex => &["PostToolUse"],
            Self::OpenCode => &["ToolExecuteAfter"],
            Self::Pi => &["ToolResult", "ToolExecutionEnd"],
        };
        for name in events {
            sandbox.hook(self.route(), &self.event(sandbox, name, session));
        }
    }
}

struct SurvivingCommand {
    signals: PathBuf,
}

impl SurvivingCommand {
    fn start(sandbox: &Sandbox, harness: Harness, session: &str, edit: &str) -> Self {
        let signals = sandbox.root.join(format!("signals-{session}"));
        std::fs::create_dir(&signals).unwrap();
        std::fs::write(
            signals.join("start.json"),
            harness.start_event(sandbox, session).to_string(),
        )
        .unwrap();
        let mut shell = sandbox
            .command("sh")
            .args([
                "-c",
                r#"
                "$SCE" hooks "$ROUTE" < "$SIGNALS/start.json" || exit 1
                (
                    while [ -d "$SIGNALS" ] && [ ! -e "$SIGNALS/edit" ]; do sleep 0.02; done
                    echo late > "$EDIT"
                    : > "$SIGNALS/edited"
                ) &
                : > "$SIGNALS/running"
                wait
                "#,
            ])
            .env("SCE", env!("CARGO_BIN_EXE_sce"))
            .env("ROUTE", harness.route())
            .env("SIGNALS", &signals)
            .env("EDIT", edit)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_for(&signals.join("running"));
        shell.kill().unwrap();
        shell.wait().unwrap();
        Self { signals }
    }

    fn edit_now(&self) {
        std::fs::write(self.signals.join("edit"), "").unwrap();
        wait_for(&self.signals.join("edited"));
    }
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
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

fn problems_of_kind<'a>(report: &'a Value, kind: &str) -> Vec<&'a Value> {
    report["problems"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|problem| problem["kind"] == kind)
        .collect()
}

fn orphan_problems(report: &Value) -> Vec<&Value> {
    problems_of_kind(report, "mutation_scope_orphaned")
}

fn stale_problems(report: &Value) -> Vec<&Value> {
    problems_of_kind(report, "mutation_scope_stale")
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

#[test]
fn edits_by_a_command_that_outlives_its_harness_are_not_credited_to_another_session() {
    for harness in HARNESSES {
        let sandbox = Sandbox::new();
        let survivor = SurvivingCommand::start(&sandbox, harness, "killed", "late.txt");

        harness.start(&sandbox, "other");
        survivor.edit_now();
        harness.finish(&sandbox, "other");

        assert!(!sandbox.commit_has_trailer("late.txt"), "{harness:?}");
    }
}

#[test]
fn doctor_warns_about_a_killed_harness_and_its_command_abandons_the_scope() {
    for harness in HARNESSES {
        if !harness.records_its_process() {
            continue;
        }
        let sandbox = Sandbox::new();
        let survivor = SurvivingCommand::start(&sandbox, harness, "it's killed", "late.txt");

        let report = sandbox.doctor(&["--fix"]);
        assert!(orphan_problems(&report).is_empty(), "{report:#}");
        let stale = stale_problems(&report);
        assert_eq!(stale.len(), 1, "{harness:?}: {report:#}");
        assert_eq!(stale[0]["severity"], "warning");
        assert_eq!(stale[0]["fixability"], "manual_only");
        let remediation = stale[0]["remediation"]["text"].as_str().unwrap();
        let (_, abandon) = remediation.split_once("with: ").unwrap();

        survivor.edit_now();
        let sce_dir = Path::new(env!("CARGO_BIN_EXE_sce")).parent().unwrap();
        let path = std::env::var_os("PATH").unwrap();
        let path = std::iter::once(sce_dir.to_path_buf()).chain(std::env::split_paths(&path));
        stdout_of(
            &sandbox
                .command("sh")
                .args(["-c", abandon])
                .current_dir(&sandbox.root)
                .env("PATH", std::env::join_paths(path).unwrap())
                .output()
                .unwrap(),
        );

        assert!(
            stale_problems(&sandbox.doctor(&[])).is_empty(),
            "{harness:?}"
        );
        harness.start(&sandbox, "next");
        sandbox.write("ai.txt");
        harness.finish(&sandbox, "next");
        assert!(sandbox.commit_has_trailer("ai.txt"), "{harness:?}");
    }
}

#[test]
fn abandoning_a_leftover_scope_by_hand_releases_the_adapters_recovery_barrier() {
    let sandbox = Sandbox::new();
    assert_eq!(sandbox.pre_bash("killed", "t0", "make-edit"), "");
    assert_eq!(sandbox.pre_bash("s1", "rejected", "make-edit"), "");
    sandbox.session_event("SessionEnd", "s1");
    assert!(sandbox.pre_bash("s2", "t1", "make-edit").contains("deny"));

    let state: Value =
        serde_json::from_slice(&std::fs::read(sandbox.adapter_state()).unwrap()).unwrap();
    sandbox.hook(
        "mutation-scope",
        &json!({ "operation": "abandon", "scope_id": state["attempts"][0]["scope_id"] }),
    );

    sandbox.ai_bash_edit("s2", "t2", "ai.txt");
    assert!(sandbox.commit_has_trailer("ai.txt"));
}

#[test]
fn unreadable_adapter_state_is_reported_and_does_not_block_other_harnesses() {
    let sandbox = Sandbox::new();
    assert_eq!(sandbox.pre_bash("s1", "t1", "make-edit"), "");
    std::fs::write(sandbox.adapter_state(), "not json").unwrap();

    let report = sandbox.doctor(&["--fix"]);
    let failures = problems_of_kind(&report, "mutation_scope_inspection_failed");
    assert_eq!(failures.len(), 1, "{report:#}");
    assert_eq!(failures[0]["fixability"], "manual_only");
    assert!(failures[0]["remediation"]["text"]
        .as_str()
        .unwrap()
        .contains("claude-mutation-scope-state.json"));

    Harness::Codex.start(&sandbox, "other");
}
