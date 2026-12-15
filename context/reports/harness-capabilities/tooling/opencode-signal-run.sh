#!/usr/bin/env bash
# E33: one `opencode run --standalone` turn whose tool call runs tests/slow.sh (sleep 20), signalled
# while the tool runs. Requires the durability probe in the lab's .opencode/plugins/.
#
# usage: opencode-signal-run.sh <lab-dir> <run-dir> <probe-mode> <INT-group|KILL-host|KILL-parent>
#   INT-group    SIGINT to the CLI's process group (terminal Ctrl-C)
#   KILL-host    SIGKILL to the process hosting the plugins (pid reported by the probe at setup)
#   KILL-parent  SIGKILL to the `opencode run` CLI process only
# env: OC (opencode binary), MODEL, SIG_AFTER (seconds after the first step starts, default 5),
#      JQ (default jq); isolate HOME and XDG_* before calling.
set -u
lab=$1; d=$2; mode=$3; target=$4
OC=${OC:-opencode}; JQ=${JQ:-jq}
rm -rf "$d"; mkdir -p "$d"
cd "$lab" || exit 2
printf '#!/usr/bin/env bash\nsleep 20\necho slow-done\n' > tests/slow.sh
OC_DUR_DIR=$d OC_DUR_MODE=$mode OC_DUR_DELAY_MS=${DELAY:-300} setsid "$OC" run --standalone --format json -m "$MODEL" \
  "Run the shell command: bash tests/slow.sh   then reply with exactly: done" > "$d/out.jsonl" 2> "$d/err.log" &
pid=$!
for _ in $(seq 1 600); do
  grep -q '"session.step.started"' "$d/delivered.jsonl" 2>/dev/null && break
  kill -0 $pid 2>/dev/null || break
  sleep 0.1
done
sleep "${SIG_AFTER:-5}"
host=$("$JQ" -r 'select(.what=="setup") | .pid' "$d/lifecycle.jsonl" 2>/dev/null | tail -1)
case $target in
  INT-group) victim=-$pid; sig=INT ;;
  KILL-host) victim=$host; sig=KILL ;;
  KILL-parent) victim=$pid; sig=KILL ;;
  *) echo "unknown target $target" >&2; exit 2 ;;
esac
echo "{\"target\":\"$target\",\"cli_pid\":$pid,\"host_pid\":${host:-null},\"ts\":\"$(date -u +%FT%T.%3NZ)\",\"cli_alive\":$(kill -0 $pid 2>/dev/null && echo true || echo false)}" > "$d/signal.json"
kill -$sig -- "$victim" 2>/dev/null
for _ in $(seq 1 150); do
  kill -0 $pid 2>/dev/null || { [ -n "$host" ] && kill -0 "$host" 2>/dev/null; } || break
  sleep 0.1
done
for p in $pid $host; do kill -0 "$p" 2>/dev/null && { kill -KILL "$p"; echo "{\"escalated\":$p}" >> "$d/signal.json"; }; done
wait $pid 2>/dev/null; echo $? > "$d/rc"
# The interrupted tool's sleep is orphaned in every target; the anchored pattern avoids matching callers.
pkill -f "^bash tests/slow[.]sh$" 2>/dev/null
true
