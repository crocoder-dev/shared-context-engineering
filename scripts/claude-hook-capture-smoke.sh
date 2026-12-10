#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
p95_limit_ms=250
model="${SCE_SMOKE_MODEL:-sonnet}"
claude_paths=()
sce_bin=""
keep=0

usage() {
  cat <<'EOF'
Usage:
  scripts/claude-hook-capture-smoke.sh --claude <path> [--claude <path>...]

Runs real headless `claude -p` sessions in a scratch repository and checks what
SCE captured: completeness against a hook-invocation log, batch order, lost
rows, and p95 hook wall time. It then runs `sce sync` against an in-process
scripted control plane and checks the outbound batch bodies: Control Plane
contract conformance, remote identities, batch size, cursor chaining, and no
local-only row. It needs Claude credentials and spends model usage.

Flags:
      --claude <path>   Claude Code executable to validate. Repeatable.
      --sce-bin <path>  SCE binary to validate. Default: release build of this
                        checkout.
      --keep            Keep the scratch directory after a passing run.
  -h, --help            Show this help text.

Environment:
  SCE_SMOKE_MODEL       Model for the sessions. Default: sonnet
EOF
}

die() {
  printf 'claude-hook-capture-smoke: %s\n' "$1" >&2
  exit 2
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --claude)
      [[ -n "${2:-}" ]] || die "--claude requires a value"
      claude_paths+=("$2")
      shift 2
      ;;
    --sce-bin)
      [[ -n "${2:-}" ]] || die "--sce-bin requires a value"
      sce_bin="$(realpath "$2")"
      shift 2
      ;;
    --keep)
      keep=1
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *) die "unknown flag '$1'" ;;
  esac
done

[[ ${#claude_paths[@]} -gt 0 ]] || die "at least one --claude <path> is required"
for tool in git jq timeout; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
done
for path in "${claude_paths[@]}"; do
  [[ -x "$path" ]] || die "Claude executable is not executable: $path"
done

cargo_cli() {
  "${repo_root}/scripts/run-cli-cargo.sh" "$@"
}

if [[ -z "$sce_bin" ]]; then
  cargo_cli build --release --manifest-path "${repo_root}/cli/Cargo.toml"
  sce_bin="${repo_root}/cli/target/release/sce"
fi

for name in "${!CLAUDE@}"; do
  case "$name" in
    CLAUDE_CODE_OAUTH_TOKEN | CLAUDE_CODE_USE_*) ;;
    CLAUDECODE | CLAUDE_CODE_* | CLAUDE_PROJECT_DIR | CLAUDE_EFFORT) unset "$name" ;;
  esac
done

write_wrapper() {
  local work="$1"
  cat >"${work}/bin/sce" <<EOF
#!/usr/bin/env bash
set -u
export XDG_STATE_HOME='${work}/state'
export XDG_CONFIG_HOME='${work}/config'
export XDG_CACHE_HOME='${work}/cache'
call="\$(mktemp -d '${work}/calls/XXXXXXXXXX')"
printf '%s' "\$*" >"\$call/argv"
cat >"\$call/stdin"
start=\$EPOCHREALTIME
'${sce_bin}' "\$@" <"\$call/stdin" >"\$call/stdout" 2>"\$call/stderr"
status=\$?
end=\$EPOCHREALTIME
printf '%s %s %s' "\$start" "\$end" "\$status" >"\$call/result"
cat "\$call/stdout"
cat "\$call/stderr" >&2
exit "\$status"
EOF
  chmod +x "${work}/bin/sce"
}

prepare_repository() {
  local work="$1" claude_path="$2"
  mkdir -p "${work}"/{bin,calls,state,config,cache,repo,sessions}
  ln -s "$(realpath "$claude_path")" "${work}/bin/claude"
  write_wrapper "$work"

  (
    cd "${work}/repo"
    git init -q
    git remote add origin https://example.invalid/sce/claude-smoke.git
    printf 'alpha needle\n' >a.txt
    printf 'bravo needle\n' >b.txt
    printf 'charlie\n' >c.txt
    git add a.txt b.txt c.txt
    git -c user.name=smoke -c user.email=smoke@example.invalid \
      -c commit.gpgsign=false commit -q -m init
    XDG_STATE_HOME="${work}/state" XDG_CONFIG_HOME="${work}/config" \
      XDG_CACHE_HOME="${work}/cache" \
      "$sce_bin" setup --claude --non-interactive >"${work}/setup.log" 2>&1
    mkdir -p .claude/commands
    printf 'Reply with the single word planned. Use no tools. $ARGUMENTS\n' \
      >.claude/commands/sce-plan.md
  )
}

run_session() {
  local work="$1" name="$2" prompt="$3"
  printf '  scenario: %s\n' "$name"
  if ! (
    cd "${work}/repo"
    PATH="${work}/bin:${PATH}" timeout 600 "${work}/bin/claude" -p "$prompt" \
      --model "$model" \
      --setting-sources project \
      --strict-mcp-config \
      --permission-mode acceptEdits \
      --output-format json \
      --allowedTools Bash Read Grep Write Agent SendMessage \
      </dev/null >"${work}/sessions/${name}.json" 2>"${work}/sessions/${name}.err"
  ); then
    printf '  scenario %s exited with an error, see %s\n' "$name" "${work}/sessions" >&2
    return 1
  fi
}

run_scenarios() {
  local work="$1" failed=0
  run_session "$work" parallel \
    'In one single message, make these four tool calls in parallel: Read a.txt, Read b.txt, Read c.txt, and Grep for "needle". After the results arrive, reply done.' || failed=1
  run_session "$work" tools \
    'Do these steps one after another and do not stop at the failure: 1. Run the Bash command: echo smoke. 2. Use the Write tool to create out.txt containing ok. 3. Run the Bash command: ls /nonexistent-smoke-path. Then reply done.' || failed=1
  run_session "$work" expansion '/sce-plan smoke' || failed=1
  run_session "$work" subagent \
    'Use the Agent tool to start exactly one general-purpose subagent with the prompt "Reply with the single word one. Use no tools." Wait for its reply. Then use SendMessage to that same agent asking it to reply with the single word two, and wait for its reply. Then use SendMessage to that same agent asking it to reply with the single word three, and wait for its reply. Never start a second agent. Then reply done.' || failed=1
  return "$failed"
}

collect_calls() {
  local work="$1" call
  for call in "${work}"/calls/*/; do
    [[ -f "${call}result" ]] || printf ' ' >"${call}result"
    [[ -f "${call}stdout" ]] || : >"${call}stdout"
    jq -nc \
      --rawfile argv "${call}argv" \
      --rawfile stdin "${call}stdin" \
      --rawfile stdout "${call}stdout" \
      --rawfile result "${call}result" \
      '($result | split(" ")) as $r | {
        argv: $argv,
        input: (try ($stdin | fromjson) catch null),
        stdout: $stdout,
        status: (if ($r | length) == 3 and $r[2] != "" then ($r[2] | tonumber) else null end),
        ms: (if ($r | length) == 3 and $r[2] != "" then (($r[1] | tonumber) - ($r[0] | tonumber)) * 1000 else null end)
      }'
  done | jq -s '.' >"${work}/calls.json"
}

read -r -d '' report_filter <<'EOF' || true
def check(ok; name; detail):
  "\(if ok then "PASS" else "FAIL" end) \(name): \(detail)";

def covered(observed; stored; name):
  (observed | unique) as $want
  | ($want - stored) as $missing
  | check(($want | length) > 0 and ($missing | length) == 0; name;
      "\($want | length) observed, \($missing | length) missing \($missing)");

def percentile95: sort | if length == 0 then null else .[((length * 0.95) | ceil) - 1] end;

$calls[0] as $calls
| $dump[0] as $dump
| [$calls[] | select(.argv == "hooks conversation-trace")] as $trace
| [$trace[] | .input | select(. != null)] as $events
| [$calls[] | select(.argv == "hooks claude-observation") | .input | select(. != null)] as $lifecycle
| def event(name): $events[] | select(.hook_event_name == name);
  ($dump.parts | map({key: .message_id, value: .}) | from_entries) as $by_message
| ($dump.parts | map(.message_id)) as $stored
| [event("PostToolBatch") | [.tool_calls[].tool_use_id]] as $batches
| [$dump.parts[] | select(.type == "prompt_expansion") | .text | fromjson] as $expansions
| [$lifecycle[]
    | select(.hook_event_name == "SubagentStop"
        and (.agent_type // "") != ""
        and (.last_assistant_message // "") != "")
    | .agent_id] as $completions
| [$calls[] | select(.ms != null) | .ms] as $times
| (
    check([$calls[] | select(.status != 0)] | length == 0; "hook exit status";
      "\($calls | length) calls, \([$calls[] | select(.status != 0)] | length) unfinished or non-zero"),
    check([$trace[] | select(.stdout != "")] | length == 0; "silent conversation-trace stdout";
      "\($trace | length) calls"),
    covered([event("PreToolUse") | "cc:attempt:\(.tool_use_id)"]; $stored;
      "every PreToolUse has an attempt row"),
    covered([event("PostToolUse") | "cc:result:\(.tool_use_id)"]; $stored;
      "every PostToolUse has a result row"),
    covered([event("PostToolUseFailure") | "cc:tool:\(.tool_use_id)"]; $stored;
      "every PostToolUseFailure has a failure row"),
    covered([$batches[][] | "cc:batch:\(.)"]; $stored;
      "no lost batch rows"),
    check([$batches[] | select(length >= 2)] | length > 0; "parallel batch exercised";
      "largest batch has \([$batches[] | length] | max // 0) calls"),
    check(
      all($batches[];
        [.[] | $by_message["cc:batch:\(.)"] // empty] as $rows
        | ($rows | length) == length
          and ($rows | map(.id)) == ($rows | map(.id) | sort)
          and ($rows | map(.text | fromjson | .batch_index)) == [range(length)]);
      "batch order"; "\($batches | length) batches"),
    check(
      all(event("PostToolUse");
        $by_message["cc:attempt:\(.tool_use_id)"] as $attempt
        | $by_message["cc:result:\(.tool_use_id)"] as $result
        | $attempt != null and $result != null and $attempt.id < $result.id);
      "attempt stored before result"; "per tool_use_id"),
    (["Read", "Grep", "Bash", "Write", "Agent", "SendMessage"]
      - [event("PostToolUse") | .tool_name]) as $absent
    | check($absent == []; "scenario tools executed"; "absent: \($absent)"),
    check(
      ($expansions | length) == ([event("UserPromptExpansion")] | length)
        and any($expansions[]; .command_name == "sce-plan");
      "/sce-plan expansion stored"; "\($expansions | length) expansion rows"),
    check(
      all($completions | unique[];
        . as $agent
        | ([$stored[] | select(startswith("cc:subagent:\($agent):"))] | unique | length)
          == ([$completions[] | select(. == $agent)] | length));
      "every subagent completion stored"; "\($completions | length) completions"),
    check(([$completions | group_by(.)[] | length] | max // 0) >= 3;
      "twice-resumed subagent exercised";
      "most completions for one agent: \([$completions | group_by(.)[] | length] | max // 0)"),
    check(
      ($dump.exported.parts | length) > 0
        and ($dump.exported.observations | length) > 0
        and all(($dump.exported.parts + $dump.exported.messages)[];
          .messageId | startswith("cc:local:") | not)
        and all($dump.exported.observations[]; .observationId | startswith("local-") | not);
      "export has no local-only row";
      "\($dump.exported.messages | length) messages, \($dump.exported.parts | length) parts, \($dump.exported.observations | length) observations exported"),
    check(
      all($dump.parts[]; .message_id | startswith("cc:local:") | not)
        and all($dump.observations[]; .observation_id | startswith("local-") | not);
      "capture writes only remote identities";
      "\($dump.parts | length) parts, \($dump.observations | length) observations stored"),
    check(($dump.violations | length) == 0; "outbound bodies conform to the contract";
      "\($dump.batches | length) batches, \($dump.violations | length) violations \($dump.violations[:3])"),
    ["cc:attempt:", "cc:result:", "cc:batch:", "cc:expansion:", "cc:subagent:"] as $prefixes
    | [$prefixes[] | . as $prefix
        | select(any($dump.exported.parts[]; .messageId | startswith($prefix)) | not)] as $absent
    | check($absent == []; "remote identities exported"; "absent: \($absent)"),
    ([$dump.parts[].message_id] | unique) as $want
    | ($want - [$dump.exported.parts[].messageId]) as $missing
    | check(($missing | length) == 0 and ($dump.unpaired_messages | length) == 0;
        "every stored part exported with its message";
        "\($want | length) stored, \($missing | length) withheld, \($dump.unpaired_messages | length) unpaired messages"),
    ([$dump.observations[].observation_id]) as $want
    | ($want - [$dump.exported.observations[].observationId]) as $missing
    | ([$dump.exported.observations[] | .payload | fromjson | .type] | unique) as $types
    | check(($missing | length) == 0
        and ($types | index("claude_stop")) != null
        and ($types | index("claude_user_prompt_submit")) != null;
        "every stored observation exported";
        "\($want | length) stored, \($missing | length) withheld, types \($types)"),
    check(($times | percentile95) != null and ($times | percentile95) <= $limit;
      "p95 hook wall time <= \($limit) ms";
      "p95 \($times | percentile95 // 0 | round) ms, max \($times | max // 0 | round) ms")
  )
EOF

check_database() {
  local work="$1"
  local databases=("${work}"/state/sce/repos/*/agent-trace.db)
  [[ ${#databases[@]} -eq 1 && -f "${databases[0]}" ]] || {
    printf 'FAIL agent trace database: not found under %s\n' "${work}/state"
    return 1
  }

  SCE_SMOKE_AGENT_TRACE_DB="${databases[0]}" SCE_SMOKE_DUMP="${work}/dump.json" \
    cargo_cli test --manifest-path "${repo_root}/cli/Cargo.toml" \
    claude_smoke_database -- --ignored >"${work}/export-test.log" 2>&1 || {
    printf 'FAIL outbound export: see %s\n' "${work}/export-test.log"
    [[ -f "${work}/dump.json" ]] || return 1
  }
  [[ -f "${work}/dump.json" ]] || {
    printf 'FAIL outbound export: the dump test did not run, see %s\n' "${work}/export-test.log"
    return 1
  }

  jq -rn --slurpfile calls "${work}/calls.json" --slurpfile dump "${work}/dump.json" \
    --argjson limit "$p95_limit_ms" "$report_filter"
}

check_error_logs() {
  local work="$1" errors transcript_absent
  errors="$(grep -rhE 'level=error .*event_id=sce\.hooks\.(conversation_trace|claude_observation)\.' \
    "${work}/state/sce/logs" "${work}/repo/context/tmp" 2>/dev/null || true)"
  transcript_absent='usage_capture_failed .*failed to open Claude transcript .*No such file or directory'
  printf 'NOTE usage capture before the transcript exists: %s\n' \
    "$(grep -cE "$transcript_absent" <<<"$errors" || true)"
  errors="$(grep -vE "$transcript_absent" <<<"$errors" || true)"
  if [[ -n "$errors" ]]; then
    printf 'FAIL no capture errors logged:\n%s\n' "$(head -n 5 <<<"$errors")"
  else
    printf 'PASS no capture errors logged\n'
  fi
}

overall=0
for claude_path in "${claude_paths[@]}"; do
  work="$(mktemp -d "${TMPDIR:-/tmp}/sce-claude-smoke.XXXXXX")"
  version="$("$claude_path" --version)"
  printf '\nClaude Code %s\n  scratch: %s\n' "$version" "$work"

  prepare_repository "$work" "$claude_path" || die "scratch setup failed, see ${work}/setup.log"

  report=""
  run_scenarios "$work" || report+=$'FAIL scenarios: a claude session exited with an error\n'
  collect_calls "$work"
  report+="$(check_database "$work" || true)"$'\n'
  report+="$(check_error_logs "$work")"

  printf '%s\n' "$report"
  if grep -q '^FAIL' <<<"$report" || ! grep -q '^PASS export' <<<"$report"; then
    printf 'RESULT: FAIL (%s). Scratch kept at %s\n' "$version" "$work"
    overall=1
  else
    printf 'RESULT: PASS (%s)\n' "$version"
    if [[ "$keep" -eq 1 ]]; then
      printf 'Scratch kept at %s\n' "$work"
    else
      rm -rf "$work"
    fi
  fi
done

exit "$overall"
