#!/usr/bin/env bash
# Observe-only Claude Code command hook: appends the raw stdin payload, wrapped as
# {recv_ts, source, event, payload}, to $CL_CAPTURE_LOG and exits 0 with no stdout.
# Optional CL_HOOK_MODE (fail|sleep|garbage|deny-bash) exercises failure modes for E25.
set -uo pipefail
jq_bin="${CL_JQ:-jq}"
log="${CL_CAPTURE_LOG:?CL_CAPTURE_LOG must be set}"
payload="$(cat)"
recv_ts="$(date -u +%Y-%m-%dT%H:%M:%S.%3NZ)"
line="$(printf '%s' "$payload" | "$jq_bin" -c --arg ts "$recv_ts" \
  '{recv_ts:$ts, source:"hook", event:(.hook_event_name // "?"), payload:.}' 2>/dev/null)" \
  || line="$("$jq_bin" -cn --arg ts "$recv_ts" --arg raw "$payload" '{recv_ts:$ts, source:"hook", event:"<unparsed>", raw:$raw}')"
( flock 9; printf '%s\n' "$line" >>"$log" ) 9>>"$log.lock"
event="$(printf '%s' "$payload" | "$jq_bin" -r '.hook_event_name // ""' 2>/dev/null)"
case "${CL_HOOK_MODE:-}:$event" in
  fail:PreToolUse) echo "capture hook intentional failure" >&2; exit 1 ;;
  block:PreToolUse) echo "capture hook intentional block (exit 2)" >&2; exit 2 ;;
  sleep:PreToolUse) sleep "${CL_HOOK_SLEEP:-10}" ;;
  garbage:PreToolUse) echo "this is not json {" ;;
esac
exit 0
