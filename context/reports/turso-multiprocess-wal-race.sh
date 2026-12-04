#!/usr/bin/env bash
# Many short-lived Turso shell processes, each inserting one unique row into a
# multiprocess-WAL database. No SCE involved.
# Usage: turso-multiprocess-wal-race.sh <dir> <processes> <in-flight> [trace:0|1]
set -euo pipefail

dir="$1"
total="$2"
jobs="$3"
trace="${4:-0}"

rm -rf "$dir"
mkdir -p "$dir/out"
db="$dir/t.db"

turso --experimental-multiprocess-wal -q -m list "$db" \
  "CREATE TABLE obs(id INTEGER PRIMARY KEY, uid TEXT NOT NULL UNIQUE, payload TEXT);" >/dev/null

worker() {
  local i="$1" db="$2" out="$3" trace="$4"
  local start end rc=0
  local log_filter=off err_file="$out/$i.stderr"
  if [[ "$trace" == 1 ]]; then
    # Trace to stderr: the shell's -t file writer drops its tail on exit.
    log_filter=turso_core::storage=debug
    err_file="$out/$i.trace"
  fi
  start="$(date +%s%N)"
  RUST_LOG="$log_filter" RUST_BACKTRACE=0 \
    turso --experimental-multiprocess-wal -q -m list "$db" \
    "PRAGMA busy_timeout=1000; INSERT INTO obs(uid, payload) VALUES('u$i', 'p$i');" \
    >"$out/$i.stdout" 2>"$err_file" || rc=$?
  end="$(date +%s%N)"
  if [[ "$trace" == 1 ]]; then
    grep -vE '^[0-9]{4}-[0-9]{2}-[0-9]{2}T.* DEBUG ' "$err_file" >"$out/$i.stderr" || true
  fi
  printf '%s %s %s %s\n' "$i" "$rc" "$start" "$end" >"$out/$i.meta"
}
export -f worker

wall_start="$(date +%s%N)"
seq 1 "$total" | xargs -P "$jobs" -I{} bash -c 'worker "$@"' _ {} "$db" "$dir/out" "$trace"
wall_end="$(date +%s%N)"

cat "$dir"/out/*.meta | sort -n >"$dir/meta.txt"
turso --experimental-multiprocess-wal -q -m list "$db" "SELECT uid FROM obs;" | sort >"$dir/persisted.txt"

clean=0 errored=0 panicked=0
: >"$dir/clean.txt"
while read -r i rc _ _; do
  if [[ "$rc" == 0 && ! -s "$dir/out/$i.stderr" && ! -s "$dir/out/$i.stdout" ]]; then
    clean=$((clean + 1))
    echo "u$i" >>"$dir/clean.txt"
  else
    errored=$((errored + 1))
    if grep -q 'panicked' "$dir/out/$i.stderr"; then
      panicked=$((panicked + 1))
    fi
  fi
done <"$dir/meta.txt"
sort -o "$dir/clean.txt" "$dir/clean.txt"

silent_lost="$(comm -23 "$dir/clean.txt" "$dir/persisted.txt" | wc -l)"
duplicates="$(uniq -d "$dir/persisted.txt" | wc -l)"
integrity="$(turso --experimental-multiprocess-wal -q -m list "$db" "PRAGMA integrity_check;" | tr '\n' ' ' | cut -c1-300)"
index_count="$(turso --experimental-multiprocess-wal -q -m list "$db" "SELECT count(*) FROM obs INDEXED BY sqlite_autoindex_obs_1 WHERE uid > '';" 2>/dev/null || echo '?')"

echo "processes=$total in_flight=$jobs wall_ms=$(((wall_end - wall_start) / 1000000))"
echo "clean_exits=$clean errored=$errored panicked=$panicked"
echo "persisted=$(wc -l <"$dir/persisted.txt") index_entries=$index_count silently_lost=$silent_lost duplicates=$duplicates"
echo "integrity=$integrity"
if (( errored > 0 )); then
  echo "error kinds:"
  cat "$dir"/out/*.stderr | grep -oE "panicked at [^:]+:[0-9]+|Error: [^\n]{0,80}|assertion[^\n]{0,80}|'[^']{0,90}'" | sort | uniq -c | sort -rn | head -10 || true
fi
