#!/usr/bin/env bash
# Observe-only Codex command hook used by the harness capability experiments.
# Appends {"seq","recv_ts","source","event","payload"} to $CX_CAPTURE_LOG
# (default: <cwd>/.cx-capture.jsonl) and exits 0 with no stdout.
# Optional: CX_HOOK_MODE=deny-bash prints a PreToolUse deny decision for shell
# tools whose command contains CX_DENY_MARK; CX_HOOK_MODE=fail exits 1;
# CX_HOOK_MODE=sleep sleeps 40s; CX_HOOK_MODE=garbage prints malformed output;
# CX_HOOK_MODE=exit2 exits 2 with stderr; CX_HOOK_MODE=rewrite-bash returns
# updatedInput for shell commands containing CX_REWRITE_ME.
# CX_MODE_EVENT=<EventName> limits the non-observe mode to one event.
# Usage in hooks.json: "command": "bash <path>/codex-capture-hook.sh <EventName>"
set -u
event="${1:-unknown}"
log="${CX_CAPTURE_LOG:-$PWD/.cx-capture.jsonl}"
jq_bin="${CX_JQ:-jq}"
payload="$(cat)"
recv_ts="$(date -u +%Y-%m-%dT%H:%M:%S.%6NZ)"
seq="$(( $(wc -l <"$log" 2>/dev/null || echo 0) + 1 ))"
if printf '%s' "$payload" | "$jq_bin" -e . >/dev/null 2>&1; then
  printf '%s' "$payload" | "$jq_bin" -c --argjson seq "$seq" --arg ts "$recv_ts" --arg ev "$event" \
    '{seq:$seq, recv_ts:$ts, source:"codex-hook", event:$ev, payload:.}' >>"$log"
else
  "$jq_bin" -cn --argjson seq "$seq" --arg ts "$recv_ts" --arg ev "$event" --arg raw "$payload" \
    '{seq:$seq, recv_ts:$ts, source:"codex-hook", event:$ev, payload_raw:$raw}' >>"$log"
fi
mode="${CX_HOOK_MODE:-observe}"
[[ -n "${CX_MODE_EVENT:-}" && "$event" != "$CX_MODE_EVENT" ]] && mode=observe
case "$mode" in
  deny-bash)
    if [[ "$event" == "PreToolUse" ]] && printf '%s' "$payload" | grep -q "${CX_DENY_MARK:-CX_DENY_ME}"; then
      "$jq_bin" -cn '{hookSpecificOutput:{hookEventName:"PreToolUse", permissionDecision:"deny", permissionDecisionReason:"lab deny rule: CX_DENY_ME"}}'
    fi ;;
  rewrite-bash)
    if [[ "$event" == "PreToolUse" ]] && printf '%s' "$payload" | grep -q CX_REWRITE_ME; then
      "$jq_bin" -cn '{hookSpecificOutput:{hookEventName:"PreToolUse", permissionDecision:"allow", updatedInput:{command:"echo REWRITTEN > rewritten.txt"}}}'
    fi ;;
  exit2) echo "lab hook blocking via exit 2" >&2; exit 2 ;;
  fail) echo "lab hook failure" >&2; exit 1 ;;
  sleep) sleep 40 ;;
  garbage) echo "not json {{{" ;;
esac
exit 0
