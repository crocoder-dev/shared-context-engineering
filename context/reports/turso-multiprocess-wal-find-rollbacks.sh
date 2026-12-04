#!/usr/bin/env bash
# Usage: turso-multiprocess-wal-find-rollbacks.sh <run-dir>
# Builds a global timeline from complete per-process traces and reports every
# time the shared WAL max_frame went backwards within one checkpoint_seq,
# together with what other processes did in the 5 ms before it.
set -euo pipefail
dir="$1"

for f in "$dir"/out/*.trace; do
  i="$(basename "$f" .trace)"
  awk -v id="$i" '
    function ts(s,   p) { split(substr(s, 12, 15), p, ":"); return p[1] * 3600 + p[2] * 60 + p[3] }
    /try_begin_read_tx: shared_max=/ {
      match($0, /shared_max=[0-9]+/); m = substr($0, RSTART + 11, RLENGTH - 11)
      match($0, /checkpoint_seq=[0-9]+/); c = substr($0, RSTART + 15, RLENGTH - 15)
      printf "%.6f %s READ max=%s seq=%s\n", ts($1), id, m, c
    }
    /rebuilding WAL state from disk/ { printf "%.6f %s REBUILD\n", ts($1), id }
    /storage::wal: [0-9]+: begin_write_tx$/ { printf "%.6f %s BEGIN_WRITE\n", ts($1), id }
    /commit_tx: schema_did_change/ { printf "%.6f %s COMMIT\n", ts($1), id }
    /restart_log$|try_restart_log_before_write: result=/ { printf "%.6f %s RESTART\n", ts($1), id }
    /blocking_checkpoint:.*state=Start/ { printf "%.6f %s CLOSE_CHECKPOINT\n", ts($1), id }
    /panicked at/ { printf "%.6f %s PANIC\n", ts($1), id }
  ' "$f"
done | sort -n >"$dir/timeline.txt"

awk '
  { t[NR] = $1; line[NR] = $0 }
  $3 == "READ" {
    split($4, a, "="); split($5, b, "="); m = a[2] + 0; s = b[2]
    if (s in hi && m < hi[s]) {
      n++
      if (n <= 4) {
        printf "\nROLLBACK %d: process %s saw max_frame=%d (seq %s) at %s, but process %s had seen %d at %s\n", n, $2, m, s, $1, who[s], hi[s], when[s]
        printf "  other processes in the preceding 5 ms:\n"
        for (k = NR - 1; k > 0 && t[k] > $1 - 0.005; k--) {
          split(line[k], f, " ")
          if (f[3] != "READ") kinds[f[3]]++
        }
        for (x in kinds) printf "    %d x %s\n", kinds[x], x
        delete kinds
      }
      gap += hi[s] - m
    }
    if (!(s in hi) || m > hi[s]) { hi[s] = m; who[s] = $2; when[s] = $1 }
  }
  END { printf "\nrollbacks of shared max_frame within one checkpoint_seq: %d (total frames dropped from view: %d)\n", n, gap }
' "$dir/timeline.txt"
