#!/usr/bin/env bash
# usage: bench.sh <sce-binary> <out-dir> [worktrees] [workers-per-worktree] [iterations]
set -uo pipefail
BIN=$1 OUT=$2 W=${3:-4} P=${4:-3} K=${5:-15}
rm -rf "$OUT"; mkdir -p "$OUT"
export HOME=$OUT/home XDG_STATE_HOME=$OUT/home/.local/state XDG_DATA_HOME=$OUT/home/.local/share \
  XDG_CONFIG_HOME=$OUT/home/.config XDG_CACHE_HOME=$OUT/home/.cache
mkdir -p "$HOME"
export GIT_AUTHOR_NAME=b GIT_AUTHOR_EMAIL=b@b GIT_COMMITTER_NAME=b GIT_COMMITTER_EMAIL=b@b
export GIT_AUTHOR_DATE="2026-01-01T00:00:00Z" GIT_COMMITTER_DATE="2026-01-01T00:00:00Z"
REPO=$OUT/repo
mkdir -p "$REPO" && cd "$REPO" && git init -q -b main && echo base > base.txt && git add . && git commit -qm init
git remote add origin https://example.invalid/bench/repo.git
"$BIN" setup --hooks --non-interactive >/dev/null 2>&1 || { echo "setup failed"; exit 1; }
for i in $(seq 1 "$W"); do git worktree add -q "$OUT/wt$i" -b "wt$i" 2>/dev/null; done

# hook <dir> <probe-file> <latency-file> <json>
hook() {
  local t0 t1 rc
  t0=$(date +%s%N)
  (cd "$1" && SCE_WRITE_PROBE=$2 "$BIN" hooks mutation-scope <<<"$4" >/dev/null 2>>"$OUT/errors.log")
  rc=$?
  t1=$(date +%s%N)
  echo "$(( (t1 - t0) / 1000 )) $rc" >>"$3"
  return $rc
}
start_json() { printf '{"operation":"start","scope_id":"%s","event_id":"%s-s","actor_kind":"claude_code","provenance":{"session_id":"sess-%s","model_id":"model-x"}}' "$1" "$1" "$2"; }
close_json() { printf '{"operation":"close","scope_id":"%s","event_id":"%s-c","actor_kind":"claude_code"}' "$1" "$1"; }

# Warm-up: first boundary on each worktree initializes the row and rebaselines.
for d in "$REPO" $(seq -f "$OUT/wt%g" 1 "$W"); do
  hook "$d" "$OUT/probe-warmup.log" "$OUT/lat-warmup.log" "$(start_json "warm-$(basename "$d")" warm)"
  hook "$d" "$OUT/probe-warmup.log" "$OUT/lat-warmup.log" "$(close_json "warm-$(basename "$d")")"
done

# Phase 1: sequential, single worker on the main worktree.
for k in $(seq 1 10); do
  s=seq-nomut-$k
  hook "$REPO" "$OUT/probe-seq-nomut.log" "$OUT/lat-seq.log" "$(start_json $s seq)"
  hook "$REPO" "$OUT/probe-seq-nomut.log" "$OUT/lat-seq.log" "$(close_json $s)"
done
for k in $(seq 1 10); do
  s=seq-mut-$k
  hook "$REPO" "$OUT/probe-seq-mut.log" "$OUT/lat-seq.log" "$(start_json $s seq)"
  echo "seq $k" >"$REPO/seq-$k.txt"
  hook "$REPO" "$OUT/probe-seq-mut.log" "$OUT/lat-seq.log" "$(close_json $s)"
done
# Replays of already processed events must be no-ops.
for k in 1 5 10; do
  hook "$REPO" "$OUT/probe-replay.log" "$OUT/lat-replay.log" "$(start_json seq-mut-$k seq)"
  hook "$REPO" "$OUT/probe-replay.log" "$OUT/lat-replay.log" "$(close_json seq-mut-$k)"
done

# Phase 2: concurrent workers across worktrees sharing one DB.
worker() {
  local dir=$1 id=$2 k s
  for k in $(seq 1 "$K"); do
    s=c-$id-$k
    hook "$dir" "$OUT/probe-conc.log" "$OUT/lat-conc.log" "$(start_json "$s" "$id")" || echo "FAIL start $s" >>"$OUT/fail.log"
    if (( k % 2 == 1 )); then echo "$s" >"$dir/$s.txt"; fi
    hook "$dir" "$OUT/probe-conc.log" "$OUT/lat-conc.log" "$(close_json "$s")" || echo "FAIL close $s" >>"$OUT/fail.log"
    if (( k % 5 == 0 )); then
      hook "$dir" "$OUT/probe-conc.log" "$OUT/lat-conc.log" "$(close_json "$s")" || echo "FAIL replay $s" >>"$OUT/fail.log"
    fi
  done
}
T0=$(date +%s%N)
for i in $(seq 1 "$W"); do
  for j in $(seq 1 "$P"); do worker "$OUT/wt$i" "w$i-$j" & done
done
wait
echo "conc_wall_ms $(( ($(date +%s%N) - T0) / 1000000 ))" >"$OUT/wall.txt"
find "$HOME" -name agent-trace.db >"$OUT/dbpath.txt"
