#!/usr/bin/env bash
# Usage: turso-multiprocess-wal-attribute-rollbacks.sh <run-dir>  (needs timeline.txt from turso-multiprocess-wal-find-rollbacks.sh)
# For each distinct rollback of the shared max_frame, report whether the first
# process to observe the lowered value had rebuilt its WAL view from disk at
# open, and whether that observation was its own first read after opening.
set -euo pipefail
dir="$1"

awk '
  $3 == "REBUILD" { rebuilt[$2] = $1 }
  $3 == "BEGIN_WRITE" || $3 == "COMMIT" { wrote_before_read[$2] = (seen_read[$2] ? wrote_before_read[$2] : 1) }
  $3 == "READ" {
    split($4, a, "="); split($5, b, "="); m = a[2] + 0; s = b[2]
    first_read = !seen_read[$2]; seen_read[$2] = 1
    if (s in hi && m < hi[s] && !(s SUBSEP m in reported)) {
      reported[s, m] = 1
      events++
      if ($2 in rebuilt) {
        from_rebuild++
        if (first_read) first_after_rebuild++
        lag = $1 - rebuilt[$2]; if (lag > maxlag) maxlag = lag; sumlag += lag
      } else {
        other++
        if (other <= 3) printf "  not explained by a rebuild: process %s at %s (first read: %s)\n", $2, $1, first_read ? "yes" : "no"
      }
    }
    if (!(s in hi) || m > hi[s]) hi[s] = m
  }
  END {
    printf "distinct rollback events: %d\n", events
    printf "  first observed by a process that rebuilt from disk at open: %d (of which its first read: %d)\n", from_rebuild, first_after_rebuild
    printf "  first observed by any other process: %d\n", other
    if (from_rebuild) printf "  rebuild -> observation lag: avg %.1f ms, max %.1f ms\n", sumlag / from_rebuild * 1000, maxlag * 1000
  }
' "$dir/timeline.txt"

echo "processes that rebuilt from disk: $(grep -c ' REBUILD$' "$dir/timeline.txt") of $(ls "$dir"/out/*.meta | wc -l)"
