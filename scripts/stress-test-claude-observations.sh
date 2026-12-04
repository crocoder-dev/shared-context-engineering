#!/usr/bin/env bash
set -euo pipefail

sce_bin="${SCE_BIN:-sce}"
old_sce_bin=""
total_attempts=1500
upgraded_attempts=600
sessions=16
max_in_flight=64
seed=""
keep_dir=0
sce_only=0

usage() {
  cat <<'EOF'
Usage:
  scripts/stress-test-claude-observations.sh [flags]

End-to-end multiprocess test for `sce hooks claude-observation` (and its
`claude-model-state` alias). Runs a built `sce` binary against isolated
temporary Git repositories and HOME/XDG directories, drives every hook through
the command that `sce setup --claude` writes into `.claude/settings.json`, and
reconciles the expected observations against rows read back from the real
repository Agent Trace DB with the Turso shell (`--experimental-multiprocess-wal`).

Phases:
  1. config       generated settings register `claude-observation` on all nine
                  lifecycle events and never the legacy alias
  2. functional   every observation type, optional/missing/invalid fields, the
                  legacy alias, raw-field exclusion, intentional replay,
                  model-state ordering, conversation capture, and post-commit
                  model attribution
  3. migrations   hooks never migrate: a repository without setup, and a real
                  migration-008 database written by --old-sce-bin, before and
                  after `sce setup` upgrades it through migration 009
  4. workload     independent `sce` processes writing observations,
                  conversation events, and diff traces to one database while
                  separate Turso processes read and run passive checkpoints and
                  real `git commit`s run the post-commit hook; run against a
                  fresh database and against the upgraded database
  5. contention   an independent Turso process holds the write lock for
                  increasing durations while hooks run

Flags:
  -n, --attempts <count>       Hook processes in the fresh-database workload. Default: 1500
      --upgraded-attempts <n>  Hook processes in the upgraded-database workload. Default: 600
  -s, --sessions <count>       Claude sessions in the workload. Default: 16
  -j, --max-in-flight <count>  Concurrent hook processes. Default: 64
      --seed <int>             Workload RNG seed. Default: random
      --sce-bin <path>         Binary under test. Default: $SCE_BIN or sce
      --old-sce-bin <path>     Pre-migration-009 binary for the upgrade phase.
                               Without it, the upgraded-database phases are skipped.
      --sce-only               Run the workload with SCE processes only: no Turso
                               shell readers or checkpointer, only hooks and commits
      --keep                   Keep the temporary directory
  -h, --help                   Show this help text

Requires git, jq, and a Turso shell (`turso`) matching the CLI's Turso version.
EOF
}

fail() {
  printf 'error: %s\n' "$1" >&2
  exit 1
}

require_value() {
  local flag="$1"
  local value="${2:-}"

  if [[ -z "$value" || "$value" == -* ]]; then
    fail "${flag} requires a value"
  fi
}

is_non_negative_integer() {
  [[ "$1" =~ ^[0-9]+$ ]]
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -n|--attempts) require_value "$1" "${2:-}"; total_attempts="$2"; shift 2 ;;
    --upgraded-attempts) require_value "$1" "${2:-}"; upgraded_attempts="$2"; shift 2 ;;
    -s|--sessions) require_value "$1" "${2:-}"; sessions="$2"; shift 2 ;;
    -j|--max-in-flight) require_value "$1" "${2:-}"; max_in_flight="$2"; shift 2 ;;
    --seed) require_value "$1" "${2:-}"; seed="$2"; shift 2 ;;
    --sce-bin) require_value "$1" "${2:-}"; sce_bin="$2"; shift 2 ;;
    --old-sce-bin) require_value "$1" "${2:-}"; old_sce_bin="$2"; shift 2 ;;
    --sce-only) sce_only=1; shift ;;
    --keep) keep_dir=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) fail "unknown flag '$1'" ;;
  esac
done

for value in "$total_attempts" "$upgraded_attempts" "$sessions" "$max_in_flight"; do
  is_non_negative_integer "$value" || fail "numeric flags must be non-negative integers"
done
(( sessions >= 1 )) || fail "sessions must be at least 1"
(( max_in_flight >= 1 )) || fail "max-in-flight must be at least 1"

for tool in git jq turso; do
  command -v "$tool" >/dev/null 2>&1 || fail "'$tool' is required on PATH"
done

resolve_bin() {
  local bin="$1"
  command -v "$bin" >/dev/null 2>&1 || fail "binary '$bin' was not found"
  if [[ "$bin" == */* ]]; then realpath "$bin"; else command -v "$bin"; fi
}

sce_bin="$(resolve_bin "$sce_bin")"
if [[ -n "$old_sce_bin" ]]; then
  old_sce_bin="$(resolve_bin "$old_sce_bin")"
fi

if [[ -z "$seed" ]]; then
  seed=$((RANDOM * 32768 + RANDOM))
fi
RANDOM="$seed"

tmp_dir="$(mktemp -d)"
background_pids=()
failures=0

cleanup() {
  local pid
  for pid in "${background_pids[@]:-}"; do
    kill "$pid" >/dev/null 2>&1 || true
  done
  if (( keep_dir == 1 || failures > 0 )); then
    printf '\nKept test directory: %s\n' "$tmp_dir"
  else
    rm -rf "$tmp_dir"
  fi
}
trap cleanup EXIT

check() {
  local label="$1"
  shift
  if "$@"; then
    printf 'ok: %s\n' "$label"
  else
    printf 'FAIL: %s\n' "$label"
    failures=$((failures + 1))
  fi
}

now_us() {
  printf '%s\n' "${EPOCHREALTIME/./}"
}

percentile() {
  local percentile="$1" file="$2" count rank
  count="$(wc -l <"$file")"
  if (( count == 0 )); then
    printf '0\n'
    return
  fi
  rank=$((((percentile * count) + 99) / 100))
  sort -n "$file" | sed -n "${rank}p"
}

count_open_db_fds() {
  local db_file="$1"
  local open_count=0
  local fd target

  for fd in /proc/[0-9]*/fd/*; do
    target="$(readlink "$fd" 2>/dev/null || true)"
    case "$target" in
      "$db_file"|"$db_file"-*) open_count=$((open_count + 1)) ;;
    esac
  done

  printf '%s\n' "$open_count"
}

# Each environment gets its own HOME/XDG roots and a bin directory whose `sce`
# is the binary the generated hook wrapper resolves from PATH.
enter_env() {
  local name="$1" bin="$2"
  env_root="$tmp_dir/$name"
  mkdir -p "$env_root/home" "$env_root/xdg-config" "$env_root/xdg-state" "$env_root/xdg-cache" "$env_root/bin"
  ln -sfn "$bin" "$env_root/bin/sce"
  export HOME="$env_root/home"
  export XDG_CONFIG_HOME="$env_root/xdg-config"
  export XDG_STATE_HOME="$env_root/xdg-state"
  export XDG_CACHE_HOME="$env_root/xdg-cache"
  export GIT_CONFIG_NOSYSTEM=1
  export GIT_CONFIG_GLOBAL="$env_root/gitconfig"
  export PATH="$env_root/bin:$base_path"
  unset SCE_CONFIG_FILE SCE_LOG_DIR SCE_LOG_LEVEL
  if [[ ! -f "$GIT_CONFIG_GLOBAL" ]]; then
    git config --global user.email stress@example.com
    git config --global user.name "Stress Test"
  fi
}

switch_env_bin() {
  ln -sfn "$1" "$env_root/bin/sce"
}

new_repo() {
  local repo="$env_root/repo"
  git init -q "$repo"
  git -C "$repo" remote add origin "https://example.com/acme/$1.git"
  printf '%s\n' "$repo"
}

run_setup() {
  local repo="$1" output
  if ! output="$(cd "$repo" && sce setup --hooks --claude --repo "$repo" </dev/null 2>&1)"; then
    printf '%s\n' "$output" >&2
    fail "'sce setup --hooks --claude' failed in '$repo'"
  fi
}

repo_db_path() {
  find "$XDG_STATE_HOME/sce/repos" -name agent-trace.db -print -quit 2>/dev/null || true
}

sql() {
  turso --experimental-multiprocess-wal -q -m list "$1" "$2"
}

settings_command() {
  local repo="$1" event="$2" subcommand="$3"
  jq -r --arg event "$event" --arg sub "sce hooks $subcommand" \
    '.hooks[$event][]?.hooks[]?.command | select(endswith($sub))' "$repo/.claude/settings.json"
}

alias_command() {
  settings_command "$1" SessionStart claude-observation | sed 's/claude-observation$/claude-model-state/'
}

# Runs one hook command exactly as Claude does: through `bash -c` with
# CLAUDE_PROJECT_DIR set, the payload on STDIN, and the repository as cwd.
# Writes "<exit>\t<stdout bytes>\t<start us>\t<end us>\t<logged event ids>".
run_hook() {
  local repo="$1" command="$2" payload_file="$3" log_dir="$4" stdout_file="$5"
  local started ended exit_code events
  mkdir -p "$log_dir"
  started="$(now_us)"
  if (cd "$repo" && CLAUDE_PROJECT_DIR="$repo" SCE_LOG_DIR="$log_dir" bash -c "$command" <"$payload_file" >"$stdout_file" 2>"$stdout_file.err"); then
    exit_code=0
  else
    exit_code=$?
  fi
  ended="$(now_us)"
  events="$(cat "$log_dir"/*.log 2>/dev/null | sed -n 's/.* event_id=\([^ ]*\) .*/\1/p' | sort | paste -sd, - || true)"
  printf '%s\t%s\t%s\t%s\t%s\n' "$exit_code" "$(wc -c <"$stdout_file")" "$started" "$ended" "${events:--}"
}

dump_observations() {
  sql "$1" "SELECT json_object('id',id,'oid',observation_id,'sid',session_id,'aid',agent_id,'harness',harness,'ms',observed_at_ms,'payload',payload) FROM agent_observations ORDER BY id"
}

dump_model_state() {
  sql "$1" "SELECT json_object('sid',session_id,'aid',agent_id,'model',model_id,'kind',observation_kind,'source',source,'ms',observed_at_ms) FROM claude_model_state ORDER BY session_id, agent_id"
}

uuid_v7_regex='^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$'

base_path="$PATH"
run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
leak_fields='"cwd":"/LEAK-cwd","transcript_path":"/nonexistent/LEAK-transcript.jsonl","prompt":"LEAK-prompt","tool_input":{"command":"LEAK-tool-input"},"permission_suggestions":[{"type":"LEAK-suggestion"}],"mcp_server":{"name":"LEAK-mcp"},"custom_instructions":"LEAK-custom","compact_summary":"LEAK-summary","last_assistant_message":"LEAK-last","agent_transcript_path":"/LEAK-agent-transcript.jsonl","background_tasks":[{"id":"LEAK-task"}],"session_crons":[{"LEAK":1}],"stop_hook_active":false'

printf 'Claude observation multiprocess test\n'
printf 'Binary under test:   %s\n' "$sce_bin"
printf 'Old binary:          %s\n' "${old_sce_bin:-<none: upgrade phases skipped>}"
printf 'Turso shell:         %s\n' "$(turso --version 2>&1 | head -1)"
printf 'Seed:                %s\n' "$seed"
printf 'Test directory:      %s\n\n' "$tmp_dir"

# ---------------------------------------------------------------------------
# Phase 1 + 2: generated config and functional matrix on a fresh database.
# ---------------------------------------------------------------------------
printf '== Phase 1: generated Claude settings\n'
enter_env fresh "$sce_bin"
fresh_repo="$(new_repo fresh)"
run_setup "$fresh_repo"
fresh_db="$(repo_db_path)"
[[ -n "$fresh_db" ]] || fail "sce setup did not create a repository Agent Trace DB"

observation_events=(SessionStart PostModelSwitch SessionEnd PreCompact PostCompact PermissionRequest PermissionDenied SubagentStart SubagentStop)
registered_ok=1
for event in "${observation_events[@]}"; do
  if [[ "$(settings_command "$fresh_repo" "$event" claude-observation | wc -l)" != 1 ]]; then
    printf '  %s: expected exactly one claude-observation registration\n' "$event"
    registered_ok=0
  fi
done
check "claude-observation is registered once on each of the nine lifecycle events" test "$registered_ok" = 1
check "generated settings never register the legacy claude-model-state alias" \
  bash -c "! grep -q 'claude-model-state' '$fresh_repo/.claude/settings.json'"
observation_registrations="$(jq '[.hooks[][]?.hooks[]?.command | select(endswith("sce hooks claude-observation"))] | length' "$fresh_repo/.claude/settings.json")"
check "claude-observation has no registrations beyond the nine events" test "$observation_registrations" = 9

printf '\n== Phase 2: functional matrix (fresh database)\n'
fx_dir="$tmp_dir/functional"
mkdir -p "$fx_dir"
new_cmd="$(settings_command "$fresh_repo" SessionStart claude-observation)"
legacy_cmd="$(alias_command "$fresh_repo")"

# name | command | expect (row|none) | expected agent_id or - | expected payload or log event | stdin payload
functional_cases=(
  "start_model|new|row|-|{\"type\":\"claude_session_start\",\"model_id\":\"claude/claude-opus-5-5\",\"source\":\"startup\"}|{\"hook_event_name\":\"SessionStart\",\"session_id\":\"fx-model\",\"source\":\"startup\",\"model\":\"claude-opus-5-5\",${leak_fields}}"
  "switch_model|new|row|-|{\"type\":\"claude_model_switch\",\"from_model\":\"claude/claude-opus-5-5\",\"to_model\":\"claude/claude-sonnet-5-5\",\"source\":\"user\"}|{\"hook_event_name\":\"PostModelSwitch\",\"session_id\":\"fx-model\",\"from_model\":\"claude-opus-5-5\",\"to_model\":\"claude/claude-sonnet-5-5\",\"source\":\"user\",${leak_fields}}"
  "start_no_model|new|row|-|{\"type\":\"claude_session_start\",\"source\":\"resume\"}|{\"hook_event_name\":\"SessionStart\",\"session_id\":\"fx-start-no-model\",\"source\":\"resume\",${leak_fields}}"
  "start_null_model|new|row|-|{\"type\":\"claude_session_start\",\"source\":\"clear\"}|{\"hook_event_name\":\"SessionStart\",\"session_id\":\"fx-start-null-model\",\"source\":\"clear\",\"model\":null}"
  "session_end|new|row|-|{\"type\":\"claude_session_end\",\"reason\":\"clear\"}|{\"hook_event_name\":\"SessionEnd\",\"session_id\":\"fx-end\",\"reason\":\"clear\",${leak_fields}}"
  "session_end_agent|new|row|agent-main-1|{\"type\":\"claude_session_end\",\"reason\":\"logout\"}|{\"hook_event_name\":\"SessionEnd\",\"session_id\":\"fx-end-agent\",\"agent_id\":\" agent-main-1 \",\"reason\":\"logout\"}"
  "pre_compact|new|row|-|{\"type\":\"claude_pre_compact\",\"trigger\":\"manual\"}|{\"hook_event_name\":\"PreCompact\",\"session_id\":\"fx-pre-compact\",\"trigger\":\"manual\",${leak_fields}}"
  "post_compact|new|row|-|{\"type\":\"claude_post_compact\",\"trigger\":\"auto\"}|{\"hook_event_name\":\"PostCompact\",\"session_id\":\"fx-post-compact\",\"trigger\":\"auto\",${leak_fields}}"
  "permission_request|new|row|-|{\"type\":\"claude_permission_request\",\"tool_name\":\"Bash\",\"permission_mode\":\"default\"}|{\"hook_event_name\":\"PermissionRequest\",\"session_id\":\"fx-perm-req\",\"tool_name\":\"Bash\",\"permission_mode\":\"default\",${leak_fields}}"
  "permission_request_no_mode|new|row|-|{\"type\":\"claude_permission_request\",\"tool_name\":\"Write\"}|{\"hook_event_name\":\"PermissionRequest\",\"session_id\":\"fx-perm-req-no-mode\",\"tool_name\":\"Write\"}"
  "permission_request_blank_mode|new|row|sub-req|{\"type\":\"claude_permission_request\",\"tool_name\":\"Edit\"}|{\"hook_event_name\":\"PermissionRequest\",\"session_id\":\"fx-perm-req-blank-mode\",\"agent_id\":\"sub-req\",\"tool_name\":\"Edit\",\"permission_mode\":\"  \"}"
  "permission_denied_fixture|new|row|-|{\"type\":\"claude_permission_denied\",\"tool_name\":\"Bash\",\"tool_use_id\":\"toolu_012skwnrdeAgJHsjxzuhefU6\",\"reason\":\"Blocked by classifier\",\"permission_mode\":\"auto\"}|FIXTURE:probe07-auto-mode-permission-denied.permission_denied.json:fx-perm-denied"
  "permission_denied_no_mode|new|row|sub-denied|{\"type\":\"claude_permission_denied\",\"tool_name\":\"Bash\",\"tool_use_id\":\"toolu_nomode\",\"reason\":\"Denied by user\"}|{\"hook_event_name\":\"PermissionDenied\",\"session_id\":\"fx-perm-denied-no-mode\",\"agent_id\":\"sub-denied\",\"tool_name\":\"Bash\",\"tool_use_id\":\"toolu_nomode\",\"reason\":\"Denied by user\"}"
  "subagent_start_fixture|new|row|ab7e37cd55658e6c6|{\"type\":\"claude_subagent_start\",\"agent_type\":\"general-purpose\"}|FIXTURE:probe10-subagent-tool-call.subagent_start.json:fx-subagent"
  "subagent_start_empty_type|new|row|sub-internal|{\"type\":\"claude_subagent_start\"}|{\"hook_event_name\":\"SubagentStart\",\"session_id\":\"fx-subagent-internal\",\"agent_id\":\"sub-internal\",\"agent_type\":\"\"}"
  "subagent_stop_fixture|new|row|ab7e37cd55658e6c6|{\"type\":\"claude_subagent_stop\",\"agent_type\":\"general-purpose\"}|FIXTURE:probe10-subagent-tool-call.subagent_stop.json:fx-subagent"
  "subagent_stop_missing_type|new|row|sub-internal|{\"type\":\"claude_subagent_stop\"}|{\"hook_event_name\":\"SubagentStop\",\"session_id\":\"fx-subagent-internal\",\"agent_id\":\"sub-internal\",${leak_fields}}"
  "alias_start_model|alias|row|-|{\"type\":\"claude_session_start\",\"model_id\":\"claude/claude-haiku-5-5\",\"source\":\"startup\"}|{\"hook_event_name\":\"SessionStart\",\"session_id\":\"fx-alias\",\"source\":\"startup\",\"model\":\"claude-haiku-5-5\"}"
  "alias_switch_model|alias|row|-|{\"type\":\"claude_model_switch\",\"from_model\":\"claude/claude-haiku-5-5\",\"to_model\":\"claude/claude-opus-5-5\",\"source\":\"user\"}|{\"hook_event_name\":\"PostModelSwitch\",\"session_id\":\"fx-alias\",\"from_model\":\"claude-haiku-5-5\",\"to_model\":\"claude-opus-5-5\",\"source\":\"user\"}"
  "alias_subagent_stop|alias|row|sub-alias|{\"type\":\"claude_subagent_stop\",\"agent_type\":\"Explore\"}|{\"hook_event_name\":\"SubagentStop\",\"session_id\":\"fx-alias-sub\",\"agent_id\":\"sub-alias\",\"agent_type\":\"Explore\",${leak_fields}}"
  "alias_pre_compact|alias|row|-|{\"type\":\"claude_pre_compact\",\"trigger\":\"auto\"}|{\"hook_event_name\":\"PreCompact\",\"session_id\":\"fx-alias-compact\",\"trigger\":\"auto\"}"
  "end_missing_reason|new|none|-|sce.hooks.claude_observation.error|{\"hook_event_name\":\"SessionEnd\",\"session_id\":\"fx-bad-end\"}"
  "denied_missing_tool_use_id|new|none|-|sce.hooks.claude_observation.error|{\"hook_event_name\":\"PermissionDenied\",\"session_id\":\"fx-bad-denied\",\"tool_name\":\"Bash\",\"reason\":\"x\"}"
  "subagent_missing_agent_id|new|none|-|sce.hooks.claude_observation.error|{\"hook_event_name\":\"SubagentStart\",\"session_id\":\"fx-bad-sub\",\"agent_type\":\"Explore\"}"
  "compact_blank_trigger|new|none|-|sce.hooks.claude_observation.error|{\"hook_event_name\":\"PreCompact\",\"session_id\":\"fx-bad-compact\",\"trigger\":\"   \"}"
  "blank_agent_id|new|none|-|sce.hooks.claude_observation.error|{\"hook_event_name\":\"SessionEnd\",\"session_id\":\"fx-bad-agent\",\"agent_id\":\"\",\"reason\":\"other\"}"
  "switch_missing_to_model|alias|none|-|sce.hooks.claude_observation.error|{\"hook_event_name\":\"PostModelSwitch\",\"session_id\":\"fx-bad-switch\",\"from_model\":\"a\",\"source\":\"user\"}"
  "missing_session_id|new|none|-|sce.hooks.claude_observation.error|{\"hook_event_name\":\"SessionEnd\",\"reason\":\"other\"}"
  "invalid_json|new|none|-|sce.hooks.claude_observation.error|{\"hook_event_name\":\"SessionEnd\","
  "unrecognized_event|new|none|-|-|{\"hook_event_name\":\"Notification\",\"session_id\":\"fx-notification\",\"message\":\"LEAK-notification\"}"
)

fixtures_dir="$(dirname "$(realpath "$0")")/../cli/src/services/hooks/claude_mutation_scope/fixtures"
observations_before_functional="$(sql "$fresh_db" 'SELECT count(*) FROM agent_observations')"
fx_results="$fx_dir/results.tsv"
: >"$fx_results"
for case_line in "${functional_cases[@]}"; do
  IFS='|' read -r name which expect agent expected payload <<<"$case_line"
  case_dir="$fx_dir/$name"
  mkdir -p "$case_dir"
  if [[ "$payload" == FIXTURE:* ]]; then
    IFS=':' read -r _ fixture fixture_session <<<"$payload"
    jq -c --arg sid "$fixture_session" '.session_id = $sid' "$fixtures_dir/$fixture" >"$case_dir/payload.json"
  else
    printf '%s' "$payload" >"$case_dir/payload.json"
  fi
  command="$new_cmd"
  [[ "$which" == alias ]] && command="$legacy_cmd"
  result="$(run_hook "$fresh_repo" "$command" "$case_dir/payload.json" "$case_dir/logs" "$case_dir/stdout")"
  session="$(jq -r '.session_id // "-"' "$case_dir/payload.json" 2>/dev/null || printf -- '-')"
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$name" "$expect" "$agent" "$expected" "cc_$session" "$result" >>"$fx_results"
done

fx_rows="$fx_dir/rows.jsonl"
dump_observations "$fresh_db" >"$fx_rows"
fx_report="$(jq -Rn --slurpfile rows "$fx_rows" --arg uuid "$uuid_v7_regex" '
  [inputs | split("\t") | {name: .[0], expect: .[1], agent: .[2], expected: .[3], sid: .[4],
     exit: .[5], stdout: .[6], start_ms: ((.[7]|tonumber)/1000|floor), end_ms: ((.[8]|tonumber)/1000|ceil), events: .[9]}]
  | map(. as $c
      | [$rows[] | select(.sid == $c.sid and .payload == $c.expected)] as $matches
      | {name, problems: ([
          (if .exit != "0" then "exit=\(.exit)" else empty end),
          (if .stdout != "0" then "stdout=\(.stdout) bytes" else empty end),
          (if .expect == "row" then
             (if ($matches | length) != 1 then "expected 1 row with payload \(.expected), found \($matches | length)" else
                ($matches[0] as $r
                 | (if $r.harness != "claude" then "harness=\($r.harness)" else empty end),
                   (if ($r.aid // "-") != $c.agent then "agent_id=\($r.aid) expected \($c.agent)" else empty end),
                   (if $r.ms < $c.start_ms or $r.ms > $c.end_ms then "observed_at_ms \($r.ms) outside process window" else empty end),
                   (if ($r.oid | test($uuid)) | not then "observation_id \($r.oid) is not a UUIDv7" else empty end),
                   (if $c.events != "-" then "unexpected log events \($c.events)" else empty end))
              end)
           else
             (if ([$rows[] | select(.sid == $c.sid)] | length) != 0 then "expected no row for \(.sid)" else empty end),
             (if .expected != "-" and (.events | split(",") | index($c.expected)) == null then "expected log event \(.expected), got \(.events)" else empty end),
             (if .expected == "-" and .events != "-" then "unexpected log events \(.events)" else empty end)
           end)
        ])})
  | map(select(.problems | length > 0))')"
fx_case_count="${#functional_cases[@]}"
check "all $fx_case_count functional cases exit 0 with empty stdout and persist exactly the expected rows" test "$fx_report" = "[]"
if [[ "$fx_report" != "[]" ]]; then
  printf '%s\n' "$fx_report" | jq -c '.[]' | sed 's/^/    /'
fi
fx_expected_rows="$(grep -c '|row|' <<<"$(printf '%s\n' "${functional_cases[@]}")")"
fx_actual_rows=$(( $(sql "$fresh_db" 'SELECT count(*) FROM agent_observations') - observations_before_functional ))
check "functional phase appended exactly $fx_expected_rows observation rows" test "$fx_actual_rows" = "$fx_expected_rows"

# The legacy alias and the new name must persist the same row shape; the
# alias rows are already reconciled above, so the alias produced output only
# through the shared implementation.
check "alias sessions produced rows through the same subcommand" \
  test "$(sql "$fresh_db" "SELECT count(*) FROM agent_observations WHERE session_id IN ('cc_fx-alias','cc_fx-alias-sub','cc_fx-alias-compact')")" = 4

leaks="$(sql "$fresh_db" "SELECT count(*) FROM agent_observations WHERE payload LIKE '%LEAK%' OR session_id LIKE '%LEAK%' OR coalesce(agent_id,'') LIKE '%LEAK%'")"
check "no raw hook field (tool_input, prompt, summaries, paths, suggestions) reached agent_observations" test "$leaks" = 0
check "no raw hook field reached claude_model_state" \
  test "$(sql "$fresh_db" "SELECT count(*) FROM claude_model_state WHERE source LIKE '%LEAK%' OR model_id LIKE '%LEAK%'")" = 0
payload_keys="$(sql "$fresh_db" "SELECT DISTINCT key FROM agent_observations, json_each(agent_observations.payload) ORDER BY key" | paste -sd, -)"
check "stored payload keys are limited to typed fields (got: $payload_keys)" \
  test "$payload_keys" = "agent_type,from_model,model_id,permission_mode,reason,source,to_model,tool_name,tool_use_id,trigger,type"

model_state="$(dump_model_state "$fresh_db" | jq -sc 'map({sid, aid, model, kind, source})')"
expected_model_state='[{"sid":"cc_fx-alias","aid":"","model":"claude/claude-opus-5-5","kind":"post_model_switch","source":"user"},{"sid":"cc_fx-model","aid":"","model":"claude/claude-sonnet-5-5","kind":"post_model_switch","source":"user"}]'
check "claude_model_state holds only the two model-bearing sessions with the latest switch" test "$model_state" = "$expected_model_state"
fx_model_ms_ok="$(sql "$fresh_db" "SELECT count(*) FROM claude_model_state s JOIN agent_observations o ON o.session_id = s.session_id AND o.observed_at_ms = s.observed_at_ms AND json_extract(o.payload,'\$.type') = 'claude_model_switch'")"
check "model-state observed_at_ms equals the winning observation's observed_at_ms" test "$fx_model_ms_ok" = 2

# Intentional replay: the same payload twice is two observations, not one.
replay_dir="$fx_dir/replay"
mkdir -p "$replay_dir"
jq -c '.session_id = "fx-replay"' "$fixtures_dir/probe11-resumed-subagent-same-agent-id.first_subagent_stop.json" >"$replay_dir/payload.json"
replay_results=()
for attempt in 1 2; do
  replay_results+=("$(run_hook "$fresh_repo" "$new_cmd" "$replay_dir/payload.json" "$replay_dir/logs-$attempt" "$replay_dir/stdout-$attempt")")
done
replay_rows="$(sql "$fresh_db" "SELECT count(*) || ',' || count(DISTINCT observation_id) || ',' || count(DISTINCT payload) FROM agent_observations WHERE session_id = 'cc_fx-replay'")"
check "replaying one SubagentStop payload stores two rows with distinct observation IDs and one payload" test "$replay_rows" = "2,2,1"

# Conversation capture and post-commit model attribution still work and keep
# reading the model state the observation hook maintains.
diff_cmd="$(settings_command "$fresh_repo" PostToolUse diff-trace)"
conv_cmd="$(settings_command "$fresh_repo" PostToolUse conversation-trace)"
prompt_cmd="$(settings_command "$fresh_repo" UserPromptSubmit conversation-trace)"
attr_dir="$fx_dir/attribution"
mkdir -p "$attr_dir"
printf '{"hook_event_name":"UserPromptSubmit","session_id":"fx-model","prompt":"LEAK-prompt please write attributed.txt"}' >"$attr_dir/prompt.json"
printf 'alpha\nbeta\ngamma\n' >"$fresh_repo/attributed.txt"
printf '{"hook_event_name":"PostToolUse","session_id":"fx-model","cwd":"%s","tool_name":"Write","tool_use_id":"toolu_fx_attr","tool_input":{"file_path":"%s/attributed.txt","content":"alpha\\nbeta\\ngamma\\n"},"tool_response":{"type":"create","filePath":"%s/attributed.txt","content":"alpha\\nbeta\\ngamma\\n","structuredPatch":[],"originalFile":null}}' \
  "$fresh_repo" "$fresh_repo" "$fresh_repo" >"$attr_dir/write.json"
run_hook "$fresh_repo" "$prompt_cmd" "$attr_dir/prompt.json" "$attr_dir/logs" "$attr_dir/prompt.out" >/dev/null
run_hook "$fresh_repo" "$diff_cmd" "$attr_dir/write.json" "$attr_dir/logs" "$attr_dir/diff.out" >/dev/null
run_hook "$fresh_repo" "$conv_cmd" "$attr_dir/write.json" "$attr_dir/logs" "$attr_dir/conv.out" >/dev/null
check "conversation-trace persisted the user prompt" grep -q 'persisted Claude text event' "$attr_dir/prompt.out"
check "conversation-trace persisted the Write patch" grep -q 'persisted Claude patch event' "$attr_dir/conv.out"
check "diff-trace resolved the model from claude_model_state" \
  test "$(sql "$fresh_db" "SELECT model_id FROM diff_traces WHERE session_id = 'cc_fx-model'")" = "claude/claude-sonnet-5-5"
check "the user prompt is stored in parts and never in agent_observations" \
  test "$(sql "$fresh_db" "SELECT (SELECT count(*) FROM parts WHERE text LIKE '%LEAK-prompt%') || ',' || (SELECT count(*) FROM agent_observations WHERE payload LIKE '%LEAK-prompt%')")" = "1,0"
sleep 2.1
(cd "$fresh_repo" && git add attributed.txt && git commit -q -m "attributed" >"$attr_dir/commit.out" 2>&1)
attribution="$(sql "$fresh_db" "SELECT trace_json FROM agent_traces ORDER BY rowid DESC LIMIT 1" \
  | jq -c '[.files[] | select(.path == "attributed.txt") | .conversations[] | .contributor] + [.metadata.sce.line_changes.ai.added]')"
check "post-commit attributed all three lines to the switched model (got $attribution)" \
  test "$attribution" = '[{"type":"ai","model_id":"claude/claude-sonnet-5-5"},3]'
check "post-commit appended the SCE co-author trailer" bash -c "git -C '$fresh_repo' log -1 --format=%B | grep -q 'Co-authored-by: SCE'"

# ---------------------------------------------------------------------------
# Phase 3: hooks never run migrations.
# ---------------------------------------------------------------------------
printf '\n== Phase 3: hooks never migrate\n'
enter_env nosetup "$sce_bin"
nosetup_repo="$(new_repo nosetup)"
mkdir -p "$nosetup_repo/.claude/hooks"
cp "$fresh_repo/.claude/hooks/run-sce-or-show-install-guidance.sh" "$nosetup_repo/.claude/hooks/"
ns_dir="$tmp_dir/nosetup-results"
mkdir -p "$ns_dir"
printf '{"hook_event_name":"Notification","session_id":"ns"}' >"$ns_dir/unrecognized.json"
ns_unrecognized="$(run_hook "$nosetup_repo" "$new_cmd" "$ns_dir/unrecognized.json" "$ns_dir/logs-unrecognized" "$ns_dir/unrecognized.out")"
check "an unrecognized event exits 0, prints nothing, and never opens or creates a database" \
  test "$(cut -f1,2 <<<"$ns_unrecognized")" = $'0\t0' -a -z "$(repo_db_path)"
printf '{"hook_event_name":"SessionStart","session_id":"ns","source":"startup","model":"claude-opus-5-5"}' >"$ns_dir/start.json"
ns_start="$(run_hook "$nosetup_repo" "$new_cmd" "$ns_dir/start.json" "$ns_dir/logs-start" "$ns_dir/start.out")"
ns_db="$(repo_db_path)"
ns_tables="-"
if [[ -n "$ns_db" ]]; then
  ns_tables="$(sql "$ns_db" "SELECT count(*) FROM sqlite_master WHERE type = 'table'")"
fi
check "a recognized event without setup fails open and logs the open failure" \
  test "$(cut -f1,2 <<<"$ns_start")" = $'0\t0' -a "$(cut -f5 <<<"$ns_start")" = "sce.hooks.claude_observation.agent_trace_db_open_failed"
check "the hook created no tables and applied no migrations (tables: $ns_tables)" test "$ns_tables" = "-" -o "$ns_tables" = 0
ns_db_file_created=0
[[ -n "$ns_db" ]] && ns_db_file_created=1

upgraded_db=""
if [[ -n "$old_sce_bin" ]]; then
  enter_env upgraded "$old_sce_bin"
  upgraded_repo="$(new_repo upgraded)"
  run_setup "$upgraded_repo"
  upgraded_db="$(repo_db_path)"
  up_dir="$tmp_dir/upgrade-results"
  mkdir -p "$up_dir"
  check "old binary wrote a migration-008 database" \
    test "$(sql "$upgraded_db" 'SELECT id FROM __sce_migrations ORDER BY id DESC LIMIT 1')" = 008_remove_post_commit_patch_intersections
  old_cmd="$(settings_command "$upgraded_repo" SessionStart claude-model-state)"
  check "old setup registered the legacy claude-model-state command" test -n "$old_cmd"

  printf '{"hook_event_name":"SessionStart","session_id":"up-old","source":"startup","model":"claude-opus-5-5"}' >"$up_dir/old-start.json"
  run_hook "$upgraded_repo" "$old_cmd" "$up_dir/old-start.json" "$up_dir/logs-old" "$up_dir/old-start.out" >/dev/null
  printf 'legacy\n' >"$upgraded_repo/legacy.txt"
  printf '{"hook_event_name":"PostToolUse","session_id":"up-old","cwd":"%s","tool_name":"Write","tool_use_id":"toolu_up_old","tool_input":{"file_path":"%s/legacy.txt","content":"legacy\\n"},"tool_response":{"type":"create","filePath":"%s/legacy.txt","content":"legacy\\n","structuredPatch":[],"originalFile":null}}' \
    "$upgraded_repo" "$upgraded_repo" "$upgraded_repo" >"$up_dir/old-write.json"
  run_hook "$upgraded_repo" "$(settings_command "$upgraded_repo" PostToolUse diff-trace)" "$up_dir/old-write.json" "$up_dir/logs-old" "$up_dir/old-write.out" >/dev/null
  sleep 2.1
  (cd "$upgraded_repo" && git add legacy.txt && git commit -q -m legacy >/dev/null 2>&1)
  legacy_snapshot_sql="SELECT (SELECT group_concat(session_id || '/' || model_id || '/' || observation_kind || '/' || observed_at_ms) FROM claude_model_state) || '|' || (SELECT count(*) FROM diff_traces) || '|' || (SELECT count(*) FROM agent_traces) || '|' || (SELECT group_concat(trace_json) FROM agent_traces)"
  legacy_snapshot="$(sql "$upgraded_db" "$legacy_snapshot_sql" | sha256sum)"
  check "old binary recorded model state, a diff trace, and an attributed commit" \
    test "$(sql "$upgraded_db" "SELECT (SELECT count(*) FROM claude_model_state) || ',' || (SELECT count(*) FROM diff_traces) || ',' || (SELECT count(*) FROM agent_traces)")" = "1,1,1"

  # New CLI installed, setup not rerun yet: the stale settings call the alias.
  switch_env_bin "$sce_bin"
  for event_file in start subagent; do
    case "$event_file" in
      start) printf '{"hook_event_name":"SessionStart","session_id":"up-old","source":"resume","model":"claude-sonnet-5-5"}' >"$up_dir/pre-setup-$event_file.json" ;;
      subagent) printf '{"hook_event_name":"SubagentStart","session_id":"up-old","agent_id":"sub-up","agent_type":"Explore"}' >"$up_dir/pre-setup-$event_file.json" ;;
    esac
    pre_setup="$(run_hook "$upgraded_repo" "$old_cmd" "$up_dir/pre-setup-$event_file.json" "$up_dir/logs-pre-setup-$event_file" "$up_dir/pre-setup-$event_file.out")"
    check "new binary via stale alias on a 008 database ($event_file) fails open and logs the open failure" \
      test "$(cut -f1,2 <<<"$pre_setup")" = $'0\t0' -a "$(cut -f5 <<<"$pre_setup")" = "sce.hooks.claude_observation.agent_trace_db_open_failed"
  done
  check "the open-failure log tells the user to run 'sce setup'" grep -rq "Run 'sce setup'" "$up_dir/logs-pre-setup-start"
  check "hooks did not apply migration 009 or create agent_observations" \
    test "$(sql "$upgraded_db" "SELECT (SELECT count(*) FROM __sce_migrations) || ',' || (SELECT count(*) FROM sqlite_master WHERE name = 'agent_observations')")" = "8,0"
  check "hooks left the pre-upgrade model state untouched" \
    test "$(sql "$upgraded_db" "$legacy_snapshot_sql" | sha256sum)" = "$legacy_snapshot"

  run_setup "$upgraded_repo"
  check "sce setup applied migration 009" \
    test "$(sql "$upgraded_db" "SELECT (SELECT count(*) FROM __sce_migrations) || ',' || (SELECT id FROM __sce_migrations ORDER BY id DESC LIMIT 1) || ',' || (SELECT count(*) FROM agent_observations)")" = "9,009_agent_observations,0"
  check "migration 009 preserved existing model state, diff traces, and agent traces byte-for-byte" \
    test "$(sql "$upgraded_db" "$legacy_snapshot_sql" | sha256sum)" = "$legacy_snapshot"
  check "rerunning setup replaced the stale claude-model-state registration" \
    bash -c "! grep -q 'claude-model-state' '$upgraded_repo/.claude/settings.json' && test \$(grep -c 'sce hooks claude-observation' '$upgraded_repo/.claude/settings.json') = 9"
  post_setup="$(run_hook "$upgraded_repo" "$(settings_command "$upgraded_repo" SessionStart claude-observation)" "$up_dir/pre-setup-start.json" "$up_dir/logs-post-setup" "$up_dir/post-setup.out")"
  check "after setup, the replayed SessionStart persists and advances model state" \
    test "$(cut -f1,2,5 <<<"$post_setup")" = $'0\t0\t-' -a \
    "$(sql "$upgraded_db" "SELECT (SELECT count(*) FROM agent_observations) || ',' || (SELECT model_id FROM claude_model_state WHERE session_id = 'cc_up-old')")" = "1,claude/claude-sonnet-5-5"
  check "upgraded database passes integrity_check" test "$(sql "$upgraded_db" 'PRAGMA integrity_check')" = ok
else
  printf 'skip: no --old-sce-bin; upgrade checks skipped\n'
fi

# ---------------------------------------------------------------------------
# Phase 4: multiprocess workload.
# ---------------------------------------------------------------------------
models=(claude-opus-5-5 claude-sonnet-5-5 claude/claude-haiku-5-5 claude-fable-5-1 claude/claude-opus-5-5)

normalize_model() {
  if [[ "$1" == claude/* ]]; then printf '%s' "$1"; else printf 'claude/%s' "$1"; fi
}

# Writes one attempt's payload file and a plan line:
# idx kind event command sid agent token expected_payload model_event
plan_attempt() {
  local idx="$1" dir="$2" plan="$3" repo="$4"
  local session=$((RANDOM % sessions))
  local raw_sid="wl-$run_id-s$session"
  local sub="sa-s$session-$((RANDOM % 4))"
  local token="tk$idx"
  local which=new agent=- kind=obs model_event=0 event expected payload mode from to model roll
  (( RANDOM % 5 == 0 )) && which=alias
  roll=$((RANDOM % 100))

  if (( roll >= 96 && ${#replayable[@]} > 0 )); then
    local original="${replayable[$((RANDOM % ${#replayable[@]}))]}"
    cp "$dir/$original.json" "$dir/$idx.json"
    sed -n "${original}p" "$plan" | awk -F'\t' -v idx="$idx" 'BEGIN{OFS="\t"} {$1=idx; print}' >>"$plan"
    return
  fi

  if (( roll < 10 )); then
    event=SessionStart; model_event=1; model="${models[$((RANDOM % ${#models[@]}))]}"
    payload="{\"hook_event_name\":\"SessionStart\",\"session_id\":\"$raw_sid\",\"source\":\"$token\",\"model\":\"$model\",$leak_fields}"
    expected="{\"type\":\"claude_session_start\",\"model_id\":\"$(normalize_model "$model")\",\"source\":\"$token\"}"
  elif (( roll < 22 )); then
    event=PostModelSwitch; model_event=1
    from="${models[$((RANDOM % ${#models[@]}))]}"; to="${models[$((RANDOM % ${#models[@]}))]}"
    payload="{\"hook_event_name\":\"PostModelSwitch\",\"session_id\":\"$raw_sid\",\"from_model\":\"$from\",\"to_model\":\"$to\",\"source\":\"$token\",$leak_fields}"
    expected="{\"type\":\"claude_model_switch\",\"from_model\":\"$(normalize_model "$from")\",\"to_model\":\"$(normalize_model "$to")\",\"source\":\"$token\"}"
  elif (( roll < 26 )); then
    event=SessionEnd
    payload="{\"hook_event_name\":\"SessionEnd\",\"session_id\":\"$raw_sid\",\"reason\":\"$token\",$leak_fields}"
    expected="{\"type\":\"claude_session_end\",\"reason\":\"$token\"}"
  elif (( roll < 31 )); then
    event=PreCompact
    payload="{\"hook_event_name\":\"PreCompact\",\"session_id\":\"$raw_sid\",\"trigger\":\"$token\",$leak_fields}"
    expected="{\"type\":\"claude_pre_compact\",\"trigger\":\"$token\"}"
  elif (( roll < 36 )); then
    event=PostCompact
    payload="{\"hook_event_name\":\"PostCompact\",\"session_id\":\"$raw_sid\",\"trigger\":\"$token\",$leak_fields}"
    expected="{\"type\":\"claude_post_compact\",\"trigger\":\"$token\"}"
  elif (( roll < 48 )); then
    event=PermissionRequest
    local agent_field="" mode_field="" mode_expected=""
    if (( RANDOM % 2 == 0 )); then agent="$sub"; agent_field="\"agent_id\":\"$sub\","; fi
    if (( RANDOM % 2 == 0 )); then mode_field="\"permission_mode\":\"acceptEdits\","; mode_expected=",\"permission_mode\":\"acceptEdits\""; fi
    payload="{\"hook_event_name\":\"PermissionRequest\",\"session_id\":\"$raw_sid\",$agent_field$mode_field\"tool_name\":\"Tool-$token\",$leak_fields}"
    expected="{\"type\":\"claude_permission_request\",\"tool_name\":\"Tool-$token\"$mode_expected}"
  elif (( roll < 56 )); then
    event=PermissionDenied
    local agent_field="" mode_field="" mode_expected=""
    if (( RANDOM % 2 == 0 )); then agent="$sub"; agent_field="\"agent_id\":\"$sub\","; fi
    if (( RANDOM % 2 == 0 )); then mode_field="\"permission_mode\":\"auto\","; mode_expected=",\"permission_mode\":\"auto\""; fi
    payload="{\"hook_event_name\":\"PermissionDenied\",\"session_id\":\"$raw_sid\",$agent_field$mode_field\"tool_name\":\"Bash\",\"tool_use_id\":\"toolu_$token\",\"reason\":\"Blocked by classifier\",$leak_fields}"
    expected="{\"type\":\"claude_permission_denied\",\"tool_name\":\"Bash\",\"tool_use_id\":\"toolu_$token\",\"reason\":\"Blocked by classifier\"$mode_expected}"
  elif (( roll < 68 )); then
    event=SubagentStart; agent="$sub"
    payload="{\"hook_event_name\":\"SubagentStart\",\"session_id\":\"$raw_sid\",\"agent_id\":\"$sub\",\"agent_type\":\"agent-$token\",$leak_fields}"
    expected="{\"type\":\"claude_subagent_start\",\"agent_type\":\"agent-$token\"}"
  elif (( roll < 80 )); then
    event=SubagentStop; agent="$sub"
    payload="{\"hook_event_name\":\"SubagentStop\",\"session_id\":\"$raw_sid\",\"agent_id\":\"$sub\",\"agent_type\":\"agent-$token\",$leak_fields}"
    expected="{\"type\":\"claude_subagent_stop\",\"agent_type\":\"agent-$token\"}"
  elif (( roll < 88 )); then
    kind=conv; event=UserPromptSubmit; which=prompt
    payload="{\"hook_event_name\":\"UserPromptSubmit\",\"session_id\":\"$raw_sid\",\"prompt\":\"LEAK-prompt $token\"}"
    expected=-
  else
    kind=diff; event=PostToolUse; which=diff
    local file="$repo/w/$token.txt"
    payload="{\"hook_event_name\":\"PostToolUse\",\"session_id\":\"$raw_sid\",\"cwd\":\"$repo\",\"tool_name\":\"Write\",\"tool_use_id\":\"toolu_w_$token\",\"tool_input\":{\"file_path\":\"$file\",\"content\":\"$token\\n\"},\"tool_response\":{\"type\":\"create\",\"filePath\":\"$file\",\"content\":\"$token\\n\",\"structuredPatch\":[],\"originalFile\":null}}"
    expected=-
  fi

  printf '%s' "$payload" >"$dir/$idx.json"
  printf '%s\t%s\t%s\t%s\tcc_%s\t%s\t%s\t%s\t%s\n' "$idx" "$kind" "$event" "$which" "$raw_sid" "$agent" "$token" "$expected" "$model_event" >>"$plan"
  if [[ "$kind" == obs ]]; then
    replayable+=("$idx")
  fi
}

run_attempt() {
  local idx="$1" dir="$2" repo="$3" command
  case "$(cut -f4 <<<"$4")" in
    new) command="$obs_cmd" ;;
    alias) command="$obs_alias_cmd" ;;
    prompt) command="$wl_prompt_cmd" ;;
    diff) command="$wl_diff_cmd" ;;
  esac
  printf '%s\t%s\n' "$idx" "$(run_hook "$repo" "$command" "$dir/$idx.json" "$dir/logs/$idx" "$dir/out/$idx")" >"$dir/res/$idx.tsv"
}

# Separate Turso processes exercise the database while hooks write:
#   - a long-lived reader issuing autocommit counts (must never decrease)
#   - a snapshot reader holding read transactions (counts inside must match)
#   - short-lived reader processes (each one a fresh connection)
#   - a passive-checkpoint loop
start_background_load() {
  if (( sce_only == 1 )); then
    mkdir -p "$2/bg"
    : >"$2/bg/long-reader.out" ; : >"$2/bg/snapshot-reader.out" ; : >"$2/bg/short-readers.out" ; : >"$2/bg/checkpointer.out"
    return
  fi
  local db="$1" dir="$2" stop="$3"
  mkdir -p "$dir/bg"
  ( while [[ ! -e "$stop" ]]; do printf 'SELECT count(*) FROM agent_observations;\n'; sleep 0.02; done \
      | turso --experimental-multiprocess-wal -q -m list "$db" >"$dir/bg/long-reader.out" 2>&1 ) &
  background_pids+=("$!")
  ( while [[ ! -e "$stop" ]]; do
      printf 'BEGIN;\nSELECT count(*) || %s || (SELECT count(*) FROM claude_model_state) FROM agent_observations;\n' "':'"
      sleep 0.25
      printf 'SELECT count(*) || %s || (SELECT count(*) FROM claude_model_state) FROM agent_observations;\nCOMMIT;\n' "':'"
    done | turso --experimental-multiprocess-wal -q -m list "$db" >"$dir/bg/snapshot-reader.out" 2>&1 ) &
  background_pids+=("$!")
  ( while [[ ! -e "$stop" ]]; do
      turso --experimental-multiprocess-wal -q -m list "$db" 'SELECT count(*) FROM agent_observations' >>"$dir/bg/short-readers.out" 2>&1 || printf 'exit=%s\n' "$?" >>"$dir/bg/short-readers.out"
      sleep 0.05
    done ) &
  background_pids+=("$!")
  ( while [[ ! -e "$stop" ]]; do printf 'PRAGMA wal_checkpoint(PASSIVE);\n'; sleep 0.05; done \
      | turso --experimental-multiprocess-wal -q -m list "$db" >"$dir/bg/checkpointer.out" 2>&1 ) &
  background_pids+=("$!")
}

# Real commits run commit-msg and post-commit (attribution plus the product's
# own passive checkpoint) while the workload writes.
start_committer() {
  local repo="$1" dir="$2" stop="$3"
  ( local n=0
    while [[ ! -e "$stop" ]]; do
      n=$((n + 1))
      printf 'commit %s\n' "$n" >"$repo/committer-$n.txt"
      if (cd "$repo" && git add "committer-$n.txt" && git commit -q -m "committer $n" >"$dir/bg/commit-$n.out" 2>&1); then
        printf '%s\tok\n' "$n" >>"$dir/bg/commits.tsv"
      else
        printf '%s\tfail\n' "$n" >>"$dir/bg/commits.tsv"
      fi
      sleep 0.7
    done ) &
  background_pids+=("$!")
}

run_workload() {
  local label="$1" repo="$2" db="$3" attempts="$4"
  local dir="$tmp_dir/workload-$label" plan stop idx in_flight=0
  plan="$dir/plan.tsv"
  stop="$dir/stop"
  mkdir -p "$dir/logs" "$dir/out" "$dir/res" "$repo/w"
  : >"$plan"
  replayable=()

  obs_cmd="$(settings_command "$repo" SessionStart claude-observation)"
  obs_alias_cmd="$(alias_command "$repo")"
  wl_prompt_cmd="$(settings_command "$repo" UserPromptSubmit conversation-trace)"
  wl_diff_cmd="$(settings_command "$repo" PostToolUse diff-trace)"

  for ((idx = 1; idx <= attempts; idx++)); do
    plan_attempt "$idx" "$dir" "$plan" "$repo"
  done

  local before_rows before_traces
  before_rows="$(sql "$db" 'SELECT count(*) FROM agent_observations')"
  before_traces="$(sql "$db" 'SELECT count(*) FROM agent_traces')"
  dump_observations "$db" >"$dir/rows-before.jsonl"

  printf '\n== Phase 4 (%s): %s independent hook processes, up to %s in flight, %s sessions\n' "$label" "$attempts" "$max_in_flight" "$sessions"
  start_background_load "$db" "$dir" "$stop"
  start_committer "$repo" "$dir" "$stop"
  sleep 0.3

  local started ended
  started="$(now_us)"
  while IFS= read -r plan_line; do
    idx="${plan_line%%$'\t'*}"
    run_attempt "$idx" "$dir" "$repo" "$plan_line" &
    in_flight=$((in_flight + 1))
    if (( in_flight >= max_in_flight )); then
      wait -n || true
      in_flight=$((in_flight - 1))
    fi
  done <"$plan"
  while (( in_flight > 0 )); do
    wait -n || true
    in_flight=$((in_flight - 1))
  done
  ended="$(now_us)"

  sleep 0.5
  touch "$stop"
  local pid
  for pid in "${background_pids[@]}"; do
    wait "$pid" 2>/dev/null || true
  done
  background_pids=()

  cat "$dir"/res/*.tsv | sort -n >"$dir/results.tsv"
  local open_fds
  open_fds="$(count_open_db_fds "$db")"

  # Reopen in a new process after every writer has exited.
  dump_observations "$db" >"$dir/rows-after.jsonl"
  dump_model_state "$db" >"$dir/model-state.jsonl"
  sql "$db" "SELECT json_object('sid',session_id,'text',text) FROM parts WHERE type = 'text' AND text LIKE 'LEAK-prompt tk%'" >"$dir/prompts.jsonl"
  sql "$db" "SELECT json_object('sid',session_id,'model',model_id,'patch',patch) FROM diff_traces WHERE patch LIKE '%/w/tk%'" >"$dir/diffs.jsonl"

  local report
  report="$(jq -n \
    --rawfile plan "$plan" --rawfile results "$dir/results.tsv" \
    --slurpfile before "$dir/rows-before.jsonl" --slurpfile after "$dir/rows-after.jsonl" \
    --slurpfile state "$dir/model-state.jsonl" --slurpfile prompts "$dir/prompts.jsonl" --slurpfile diffs "$dir/diffs.jsonl" \
    --arg uuid "$uuid_v7_regex" '
    def lines($s): $s | split("\n") | map(select(length > 0) | split("\t"));
    (lines($results) | map({key: .[0], value: {exit: .[1], stdout: (.[2]|tonumber), start_ms: ((.[3]|tonumber)/1000|floor), end_ms: ((.[4]|tonumber)/1000|ceil), dur_ms: (((.[4]|tonumber) - (.[3]|tonumber))/1000 | floor), events: (if .[5] == "-" then [] else (.[5] | split(",")) end)}}) | from_entries) as $res
    | (lines($plan) | map({idx: .[0], kind: .[1], event: .[2], cmd: .[3], sid: .[4], agent: .[5], token: .[6], expected: .[7], model_event: (.[8] == "1")} + ($res[.[0]] // {exit: "missing", stdout: -1, start_ms: 0, end_ms: 0, dur_ms: 0, events: []}))) as $attempts
    | ($before | map(.id)) as $old_ids
    | ($after | map(select(.id as $id | $old_ids | index($id) | not))) as $new_rows
    | ($new_rows | map(. + {token: ((.payload | capture("(?<t>tk[0-9]+)").t) // "none")})) as $rows
    | ($rows | group_by(.token) | map({key: .[0].token, value: .}) | from_entries) as $by_token
    | ($attempts | map(select(.kind == "obs"))) as $obs
    | ($obs | group_by(.token) | map(. as $sends
        | ($by_token[$sends[0].token] // []) as $stored
        | ($sends | map(select((.events // []) | any(. == "sce.hooks.claude_observation.agent_observation_write_failed" or . == "sce.hooks.claude_observation.agent_trace_db_open_failed"))) | length) as $logged_failures
        | {token: $sends[0].token, sends: ($sends | length), stored: ($stored | length), logged_failures: $logged_failures,
           wrong_payload: ($stored | map(select(.payload != $sends[0].expected)) | length),
           wrong_identity: ($stored | map(select(.sid != $sends[0].sid or (.aid // "-") != $sends[0].agent or .harness != "claude")) | length),
           bad_uuid: ($stored | map(select(.oid | test($uuid) | not)) | length),
           outside_window: ($stored | map(. as $r | select([$sends[] | select($r.ms >= .start_ms and $r.ms <= .end_ms)] | length == 0)) | length)})) as $tokens
    | {
        processes: ($attempts | length),
        observation_attempts: ($obs | length),
        replay_sends: ($tokens | map(select(.sends > 1) | .sends - 1) | add // 0),
        alias_attempts: ($obs | map(select(.cmd == "alias")) | length),
        subagent_attempts: ($obs | map(select(.agent != "-")) | length),
        by_event: ($obs | group_by(.event) | map({key: .[0].event, value: length}) | from_entries),
        nonzero_exit: ($attempts | map(select(.exit != "0")) | length),
        nonempty_stdout: ($obs | map(select(.stdout != 0)) | length),
        persisted_rows: ($rows | length),
        expected_rows: ($tokens | map(.sends - .logged_failures) | add // 0),
        logged_write_failures: ($tokens | map(.logged_failures) | add // 0),
        missing_rows: ($tokens | map(select(.stored < .sends - .logged_failures) | (.sends - .logged_failures - .stored)) | add // 0),
        unexpected_duplicates: ($tokens | map(select(.stored > .sends) | .stored - .sends) | add // 0),
        rows_without_attempt: (($obs | map(.token) | unique) as $obs_tokens | $rows | map(select(.token as $t | $obs_tokens | index($t) | not)) | length),
        wrong_payload: ($tokens | map(.wrong_payload) | add // 0),
        wrong_identity: ($tokens | map(.wrong_identity) | add // 0),
        bad_uuid: ($tokens | map(.bad_uuid) | add // 0),
        observed_at_outside_process_window: ($tokens | map(.outside_window) | add // 0),
        duplicate_observation_ids: (($after | length) - ($after | map(.oid) | unique | length)),
        preexisting_rows_changed: (($before | length) - ([$after[] | select(.id as $id | $old_ids | index($id))] | length)
                                   + ([$before[], $after[]] | group_by(.id) | map(select(length == 2 and .[0] != .[1])) | length)),
        unexpected_log_events: ($attempts | map(.events[]) | map(select(. != "sce.hooks.claude_observation.agent_observation_write_failed")) | group_by(.) | map({key: .[0], value: length}) | from_entries),
        leaked_raw_fields: ($rows | map(select((.payload | test("LEAK")) or ((.aid // "") | test("LEAK")))) | length),
        model_state: (
          $obs | map(select(.model_event and .agent == "-")) | group_by(.sid) | map(. as $sends
            | ($sends[0].sid) as $sid
            | ($sends | map(.token) | unique) as $toks
            | ([$rows[] | select(.sid == $sid and (.token as $t | $toks | index($t)))
                | {ms, rank: (if (.payload | fromjson | .type) == "claude_model_switch" then 1 else 0 end),
                   model: (.payload | fromjson | (.to_model // .model_id)), source: (.payload | fromjson | .source)}]
            | sort_by([.ms, .rank, .model, .source]) | last) as $winner
            | ([$state[] | select(.sid == $sid and .aid == "")] | first) as $register
            | (any($sends[]; (.events // []) | any(. == "sce.hooks.claude_observation.agent_trace_db_write_failed"))) as $unverifiable
            | {sid: $sid, ok: ($unverifiable or ($winner != null and $register != null
                and $register.model == $winner.model and $register.source == $winner.source and $register.ms == $winner.ms
                and $register.kind == (if $winner.rank == 1 then "post_model_switch" else "session_start" end))),
               unverifiable: $unverifiable})
          | {sessions: length, matching: (map(select(.ok and (.unverifiable | not))) | length), unverifiable: (map(select(.unverifiable)) | length), mismatched: map(select(.ok | not) | .sid)}),
        subagent_rows_in_model_state: ([$state[] | select(.aid != "")] | length),
        conversation: (
          ($attempts | map(select(.kind == "conv"))) as $c
          | {attempts: ($c | length),
             stored: ([$prompts[] | .text | capture("(?<t>tk[0-9]+)").t] | length),
             missing: ([$c[] | .token as $t | select(([$prompts[] | select(.text | endswith(" " + $t))] | length) == 0)] | length),
             duplicates: (([$prompts[] | .text] | length) - ([$prompts[] | .text] | unique | length))}),
        diff_traces: (
          ($attempts | map(select(.kind == "diff"))) as $d
          | {attempts: ($d | length),
             stored: ($diffs | length),
             missing: ([$d[] | .token as $t | select(([$diffs[] | select(.patch | contains("/w/" + $t + ".txt"))] | length) == 0)] | length),
             with_model: ([$diffs[] | select(.model != null)] | length)}),
        durations_ms: ($attempts | map(.dur_ms)),
        obs_durations_ms: ($obs | map(.dur_ms)),
        session_end_over_1500ms: ($obs | map(select(.event == "SessionEnd" and .dur_ms > 1500)) | length)
      }')"
  printf '%s\n' "$report" >"$dir/report.json"
  jq -r '.durations_ms[]' <<<"$report" >"$dir/durations.txt"
  jq -r '.obs_durations_ms[]' <<<"$report" >"$dir/obs-durations.txt"

  # Background process evidence.
  local long_errors long_decreases snapshot_mismatch snapshot_pairs short_errors short_reads checkpoints checkpoint_errors checkpointed_frames busy_checkpoints commits_ok commits_failed new_traces
  long_errors="$(grep -cvE '^[0-9]+$' "$dir/bg/long-reader.out" || true)"
  long_decreases="$(awk 'NR > 1 && $1 < prev {d++} {prev = $1} END {print d + 0}' "$dir/bg/long-reader.out")"
  snapshot_pairs="$(grep -cE '^[0-9]+:[0-9]+$' "$dir/bg/snapshot-reader.out" || true)"
  snapshot_mismatch="$( (grep -E '^[0-9]+:[0-9]+$' "$dir/bg/snapshot-reader.out" || true) | awk 'NR % 2 == 1 {first = $0; next} $0 != first {m++} END {print m + 0}')"
  short_reads="$(wc -l <"$dir/bg/short-readers.out")"
  short_errors="$(grep -cvE '^[0-9]+$' "$dir/bg/short-readers.out" || true)"
  checkpoints="$(grep -cE '^[0-9-]*\|[0-9-]*\|[0-9-]*$' "$dir/bg/checkpointer.out" || true)"
  checkpoint_errors="$(grep -cvE '^[0-9-]*\|[0-9-]*\|[0-9-]*$' "$dir/bg/checkpointer.out" || true)"
  busy_checkpoints="$(grep -cE '^1\|' "$dir/bg/checkpointer.out" || true)"
  checkpointed_frames="$(awk -F'|' '{s += $3} END {print s + 0}' "$dir/bg/checkpointer.out")"
  commits_ok="$(grep -c 'ok$' "$dir/bg/commits.tsv" || true)"
  commits_failed="$(grep -c 'fail$' "$dir/bg/commits.tsv" || true)"
  new_traces=$(( $(sql "$db" 'SELECT count(*) FROM agent_traces') - before_traces ))

  local integrity rows_before_truncate rows_after_truncate truncate_result wal_size_after
  integrity="$(sql "$db" 'PRAGMA integrity_check')"
  rows_before_truncate="$(sql "$db" 'SELECT count(*) || ":" || (SELECT count(*) FROM claude_model_state) || ":" || (SELECT count(*) FROM messages) FROM agent_observations')"
  truncate_result="$(sql "$db" 'PRAGMA wal_checkpoint(TRUNCATE)')"
  wal_size_after="$(stat -c %s "$db-wal" 2>/dev/null || printf 0)"
  rows_after_truncate="$(sql "$db" 'SELECT count(*) || ":" || (SELECT count(*) FROM claude_model_state) || ":" || (SELECT count(*) FROM messages) FROM agent_observations')"

  local p50 p95 p99 max obs_p50 obs_p95 obs_p99 obs_max elapsed_ms
  p50="$(percentile 50 "$dir/durations.txt")"; p95="$(percentile 95 "$dir/durations.txt")"
  p99="$(percentile 99 "$dir/durations.txt")"; max="$(percentile 100 "$dir/durations.txt")"
  obs_p50="$(percentile 50 "$dir/obs-durations.txt")"; obs_p95="$(percentile 95 "$dir/obs-durations.txt")"
  obs_p99="$(percentile 99 "$dir/obs-durations.txt")"; obs_max="$(percentile 100 "$dir/obs-durations.txt")"
  elapsed_ms=$(( (ended - started) / 1000 ))

  printf '\nResults (%s database)\n' "$label"
  jq -r '
    "  Hook processes launched:            \(.processes) (\(.observation_attempts) observation, \(.conversation.attempts) conversation-trace, \(.diff_traces.attempts) diff-trace)",
    "  Observation attempts by event:      \(.by_event | to_entries | map("\(.key)=\(.value)") | join(" "))",
    "  Via legacy alias / from subagents:  \(.alias_attempts) / \(.subagent_attempts)",
    "  Intentional replay sends:           \(.replay_sends)",
    "  Expected observation rows:          \(.expected_rows)",
    "  Persisted observation rows:         \(.persisted_rows)",
    "  Missing rows:                       \(.missing_rows)",
    "  Unexpected duplicate rows:          \(.unexpected_duplicates)",
    "  Rows with no matching attempt:      \(.rows_without_attempt)",
    "  Logged (fail-open) write failures:  \(.logged_write_failures)",
    "  Wrong payload / identity / UUID:    \(.wrong_payload) / \(.wrong_identity) / \(.bad_uuid)",
    "  observed_at outside process window: \(.observed_at_outside_process_window)",
    "  Duplicate observation_id values:    \(.duplicate_observation_ids)",
    "  Pre-existing rows changed/lost:     \(.preexisting_rows_changed)",
    "  Raw-field leaks:                    \(.leaked_raw_fields)",
    "  Non-zero exits / non-empty stdout:  \(.nonzero_exit) / \(.nonempty_stdout)",
    "  Unexpected log events:              \(.unexpected_log_events)",
    "  Model-state sessions verified:      \(.model_state.matching)/\(.model_state.sessions) (unverifiable \(.model_state.unverifiable), mismatched \(.model_state.mismatched))",
    "  Subagent rows in claude_model_state: \(.subagent_rows_in_model_state)",
    "  Conversation prompts stored:        \(.conversation.stored)/\(.conversation.attempts) (missing \(.conversation.missing), duplicates \(.conversation.duplicates))",
    "  Diff traces stored:                 \(.diff_traces.stored)/\(.diff_traces.attempts) (missing \(.diff_traces.missing), with model \(.diff_traces.with_model))",
    "  SessionEnd hooks over 1500ms:       \(.session_end_over_1500ms)"' <<<"$report"
  printf '  Workload wall time:                 %sms\n' "$elapsed_ms"
  printf '  Hook latency ms (all, incl. wrapper):  p50=%s p95=%s p99=%s max=%s\n' "$p50" "$p95" "$p99" "$max"
  printf '  Hook latency ms (observation hooks):   p50=%s p95=%s p99=%s max=%s\n' "$obs_p50" "$obs_p95" "$obs_p99" "$obs_max"
  printf '  Long-lived reader: %s reads, %s errors, %s decreases\n' "$(wc -l <"$dir/bg/long-reader.out")" "$long_errors" "$long_decreases"
  printf '  Snapshot reader:   %s read transactions, %s with a changed snapshot\n' "$((snapshot_pairs / 2))" "$snapshot_mismatch"
  printf '  Short-lived readers: %s processes, %s errors\n' "$short_reads" "$short_errors"
  printf '  Passive checkpoints (Turso process): %s run, %s busy, %s frames checkpointed, %s errors\n' "$checkpoints" "$busy_checkpoints" "$checkpointed_frames" "$checkpoint_errors"
  printf '  Commits during workload: %s ok, %s failed, %s new agent_traces rows\n' "$commits_ok" "$commits_failed" "$new_traces"
  printf '  Open DB handles after exit: %s\n' "$open_fds"
  printf '  integrity_check: %s\n' "$integrity"
  printf '  Rows (obs:model_state:messages) before/after TRUNCATE checkpoint: %s / %s (checkpoint %s, WAL bytes after %s)\n' "$rows_before_truncate" "$rows_after_truncate" "$truncate_result" "$wal_size_after"

  check "[$label] every hook process exited 0" test "$(jq .nonzero_exit <<<"$report")" = 0
  check "[$label] every observation hook printed nothing" test "$(jq .nonempty_stdout <<<"$report")" = 0
  check "[$label] no observation silently lost" test "$(jq .missing_rows <<<"$report")" = 0
  check "[$label] no unexpected duplicate observations" test "$(jq '.unexpected_duplicates + .rows_without_attempt + .duplicate_observation_ids' <<<"$report")" = 0
  check "[$label] every row has the exact payload, session, agent, harness, and a UUIDv7" \
    test "$(jq '.wrong_payload + .wrong_identity + .bad_uuid' <<<"$report")" = 0
  check "[$label] every observed_at_ms falls inside its own process's lifetime" test "$(jq .observed_at_outside_process_window <<<"$report")" = 0
  check "[$label] pre-existing rows are unchanged" test "$(jq .preexisting_rows_changed <<<"$report")" = 0
  check "[$label] no raw hook fields stored" test "$(jq .leaked_raw_fields <<<"$report")" = 0
  check "[$label] no unexpected error logs" test "$(jq '.unexpected_log_events | length' <<<"$report")" = 0
  check "[$label] claude_model_state matches the ordering winner for every session" test "$(jq '.model_state.mismatched | length' <<<"$report")" = 0
  check "[$label] subagent observations never wrote claude_model_state" test "$(jq .subagent_rows_in_model_state <<<"$report")" = 0
  check "[$label] conversation capture lost and duplicated nothing" test "$(jq '.conversation.missing + .conversation.duplicates' <<<"$report")" = 0
  check "[$label] every diff trace persisted" test "$(jq .diff_traces.missing <<<"$report")" = 0
  if (( sce_only == 0 )); then
    check "[$label] long-lived reader saw no errors and no decreasing counts" test "$long_errors:$long_decreases" = "0:0"
    check "[$label] read transactions kept a stable snapshot across concurrent commits" test "$snapshot_mismatch" = 0 -a "$snapshot_pairs" -gt 0
    check "[$label] short-lived reader processes saw no errors" test "$short_errors" = 0
    check "[$label] passive checkpoints ran without errors" test "$checkpoint_errors" = 0 -a "$checkpoints" -gt 0
  fi
  check "[$label] every concurrent commit produced an agent_traces row" test "$commits_failed" = 0 -a "$commits_ok" = "$new_traces" -a "$commits_ok" -gt 0
  check "[$label] no process holds the database open after exit" test "$open_fds" = 0
  check "[$label] database passes integrity_check" test "$integrity" = ok
  check "[$label] row counts are unchanged after a TRUNCATE checkpoint" test "$rows_before_truncate" = "$rows_after_truncate"

  summary_lines+=("$label: processes=$(jq .processes <<<"$report") observation_attempts=$(jq .observation_attempts <<<"$report") expected_rows=$(jq .expected_rows <<<"$report") persisted=$(jq .persisted_rows <<<"$report") missing=$(jq .missing_rows <<<"$report") duplicates=$(jq .unexpected_duplicates <<<"$report") logged_failures=$(jq .logged_write_failures <<<"$report") p50=${obs_p50}ms p95=${obs_p95}ms p99=${obs_p99}ms max=${obs_max}ms integrity=$integrity")
}

summary_lines=()
enter_env fresh "$sce_bin"
run_workload fresh "$fresh_repo" "$fresh_db" "$total_attempts"
if [[ -n "$upgraded_db" ]]; then
  enter_env upgraded "$sce_bin"
  run_workload upgraded "$upgraded_repo" "$upgraded_db" "$upgraded_attempts"
fi

# ---------------------------------------------------------------------------
# Phase 5: write-lock contention from an independent process.
# ---------------------------------------------------------------------------
printf '\n== Phase 5: write-lock contention\n'
enter_env contention "$sce_bin"
contention_repo="$(new_repo contention)"
run_setup "$contention_repo"
contention_db="$(repo_db_path)"
contention_cmd="$(settings_command "$contention_repo" SessionStart claude-observation)"
contention_dir="$tmp_dir/contention"
mkdir -p "$contention_dir"

hold_write_lock() {
  local seconds="$1" label="$2"
  ( { printf 'BEGIN IMMEDIATE;\n'
      printf "INSERT INTO agent_observations (observation_id, session_id, harness, observed_at_ms, payload) VALUES ('holder-%s', 'holder', 'stress-holder', 0, '{}');\n" "$label"
      sleep "$seconds"
      printf 'COMMIT;\n'
    } | turso --experimental-multiprocess-wal -q -m list "$contention_db" >"$contention_dir/holder-$label.out" 2>&1 ) &
  holder_pid=$!
  sleep 0.3
}

contention_round() {
  local label="$1" hold="$2" expect="$3"
  local round_dir="$contention_dir/$label" i
  mkdir -p "$round_dir"
  local events=(SessionEnd PreCompact PostCompact PermissionRequest PermissionDenied SubagentStart SubagentStop SessionStart PostModelSwitch)
  hold_write_lock "$hold" "$label"
  local hold_started
  hold_started="$(now_us)"
  for i in "${!events[@]}"; do
    local event="${events[$i]}" payload
    case "$event" in
      SessionEnd) payload='{"hook_event_name":"SessionEnd","reason":"'"$label"'"' ;;
      PreCompact|PostCompact) payload='{"hook_event_name":"'"$event"'","trigger":"'"$label"'"' ;;
      PermissionRequest) payload='{"hook_event_name":"PermissionRequest","tool_name":"'"$label"'"' ;;
      PermissionDenied) payload='{"hook_event_name":"PermissionDenied","tool_name":"Bash","tool_use_id":"'"$label"'","reason":"x"' ;;
      SubagentStart|SubagentStop) payload='{"hook_event_name":"'"$event"'","agent_id":"sub","agent_type":"'"$label"'"' ;;
      SessionStart) payload='{"hook_event_name":"SessionStart","source":"'"$label"'","model":"claude-opus-5-5"' ;;
      PostModelSwitch) payload='{"hook_event_name":"PostModelSwitch","from_model":"a","to_model":"b","source":"'"$label"'"' ;;
    esac
    printf '%s,"session_id":"ct-%s"}' "$payload" "$label" >"$round_dir/$i.json"
    ( printf '%s\t%s\n' "$event" "$(run_hook "$contention_repo" "$contention_cmd" "$round_dir/$i.json" "$round_dir/logs-$i" "$round_dir/out-$i")" >"$round_dir/res-$i.tsv" ) &
  done
  wait $(jobs -p | grep -v "^$holder_pid$") 2>/dev/null || true
  wait "$holder_pid" || true
  local stored
  stored="$(sql "$contention_db" "SELECT count(*) FROM agent_observations WHERE session_id = 'cc_ct-$label'")"
  local model_rows
  model_rows="$(sql "$contention_db" "SELECT count(*) FROM claude_model_state WHERE session_id = 'cc_ct-$label'")"
  printf '  %s: lock held %ss by an independent Turso process; %s hooks fired at once\n' "$label" "$hold" "${#events[@]}"
  local line event exit_code stdout_bytes started ended logged
  local exits_ok=1 failures_logged=0 max_ms=0
  for i in "${!events[@]}"; do
    IFS=$'\t' read -r event exit_code stdout_bytes started ended logged <"$round_dir/res-$i.tsv"
    local ms=$(( (ended - started) / 1000 ))
    (( ms > max_ms )) && max_ms=$ms
    [[ "$exit_code:$stdout_bytes" == "0:0" ]] || exits_ok=0
    [[ "$logged" != "-" ]] && failures_logged=$((failures_logged + 1))
    printf '    %-18s exit=%s stdout=%sB %6sms logged=%s\n' "$event" "$exit_code" "$stdout_bytes" "$ms" "$logged"
  done
  local attempts_line
  attempts_line="$(cat "$round_dir"/logs-*/*.log 2>/dev/null | grep -o 'failed after [0-9]* attempt(s)' | sort | uniq -c | paste -sd';' - || true)"
  printf '    rows stored=%s model_state rows=%s; retry exhaustion messages: %s\n' "$stored" "$model_rows" "${attempts_line:-none}"
  check "[$label] every hook exited 0 with empty stdout while the lock was held" test "$exits_ok" = 1
  case "$expect" in
    persist)
      check "[$label] every observation persisted after the lock cleared and nothing was logged" \
        test "$stored:$model_rows:$failures_logged" = "${#events[@]}:1:0" ;;
    fail-open)
      check "[$label] no observation persisted, every hook logged its exhausted retries" \
        test "$stored:$failures_logged" = "0:${#events[@]}"
      check "[$label] model-bearing hooks logged both the model-state and the observation failure" \
        bash -c "cat '$round_dir'/logs-7/*.log '$round_dir'/logs-8/*.log | grep -c 'agent_trace_db_write_failed' | grep -qx 2 && cat '$round_dir'/logs-7/*.log '$round_dir'/logs-8/*.log | grep -c 'agent_observation_write_failed' | grep -qx 2" ;;
  esac
  contention_max_ms["$label"]="$max_ms"
}

declare -A contention_max_ms
contention_round short-hold 0.4 persist
contention_round medium-hold 3 persist
contention_round long-hold 13 fail-open
check "contention database passes integrity_check" test "$(sql "$contention_db" 'PRAGMA integrity_check')" = ok
check "every lock holder committed its own row" \
  test "$(sql "$contention_db" "SELECT count(*) FROM agent_observations WHERE harness = 'stress-holder'")" = 3

printf '\nSummary\n'
for line in "${summary_lines[@]}"; do
  printf '  %s\n' "$line"
done
printf '  contention max hook latency: short-hold=%sms medium-hold=%sms long-hold=%sms\n' \
  "${contention_max_ms[short-hold]}" "${contention_max_ms[medium-hold]}" "${contention_max_ms[long-hold]}"
printf '  unconfigured repository: recognized event created an empty database file: %s\n' "$( (( ns_db_file_created == 1 )) && printf yes || printf no)"
printf '  failed checks: %s\n' "$failures"

if (( failures > 0 )); then
  exit 1
fi
