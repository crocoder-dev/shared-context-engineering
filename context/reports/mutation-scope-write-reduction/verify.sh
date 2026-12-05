#!/usr/bin/env bash
# usage: verify.sh <run-dir>
R=$1; DB=$(cat "$R/dbpath.txt"); cd "$R/repo" || exit 1
q() { turso -q -m list "$DB" "$1"; }
fail=0; check() { if [ "$2" == "$3" ]; then echo "  ok   $1 = $2"; else echo "  FAIL $1: got $2 expected $3"; fail=1; fi; }

check "scopes"            "$(q "SELECT count(*) FROM mutation_trace_scopes")" 205
check "non-closed scopes" "$(q "SELECT count(*) FROM mutation_trace_scopes WHERE status != 'closed'")" 0
check "processed events"  "$(q "SELECT count(*) FROM mutation_trace_processed_events")" 410
check "provenance rows"   "$(q "SELECT count(*) FROM mutation_trace_scope_provenance")" 205
check "provenance session mismatches" "$(q "SELECT scope_id || '|' || session_id FROM mutation_trace_scope_provenance" | awk -F'|' '
   { s=$1; if (s ~ /^c-/) { sub(/^c-/, "", s); sub(/-[0-9]+$/, "", s) } else { sub(/-.*/, "", s) } if ($2 != "sess-" s) bad++ }
   END { print bad+0 }')" 0
check "exclusive events without exactly one matching active scope" "$(q "SELECT count(*) FROM mutation_trace_events e
   WHERE attribution_kind = 'ai_exclusive' AND (
     (SELECT count(*) FROM mutation_trace_event_active_scopes a WHERE a.worktree_id = e.worktree_id AND a.revision = e.revision) != 1
     OR NOT EXISTS (SELECT 1 FROM mutation_trace_event_active_scopes a WHERE a.worktree_id = e.worktree_id AND a.revision = e.revision AND a.scope_id = e.attribution_scope_id))")" 0
check "contended events with < 2 active scopes" "$(q "SELECT count(*) FROM mutation_trace_events e
   WHERE attribution_kind = 'ai_contended' AND
     (SELECT count(*) FROM mutation_trace_event_active_scopes a WHERE a.worktree_id = e.worktree_id AND a.revision = e.revision) < 2")" 0
check "orphan active-scope rows" "$(q "SELECT count(*) FROM mutation_trace_event_active_scopes a
   WHERE NOT EXISTS (SELECT 1 FROM mutation_trace_events e WHERE e.worktree_id = a.worktree_id AND e.revision = a.revision)")" 0

# Cursor chain continuity and per-file attribution, per worktree.
declare -A seen
bad_chain=0 bad_attr=0 ineligible_files=0 files=0
for wt in $(q "SELECT worktree_id FROM mutation_trace_worktrees"); do
  prev=""
  while IFS='|' read -r rev before after kind scope; do
    [ -n "$prev" ] && [ "$prev" != "$before" ] && bad_chain=$((bad_chain+1))
    prev=$after
    for f in $(git diff-tree -r --name-only "$before" "$after"); do
      files=$((files+1)); seen[$f]=$(( ${seen[$f]:-0} + 1 ))
      owner=${f%.txt}; owner=${owner/#seq-/seq-mut-}
      [ "$kind" == "ai_exclusive" ] && [ "$scope" != "$owner" ] && bad_attr=$((bad_attr+1))
      [ "$kind" == "ineligible_unscoped" ] && ineligible_files=$((ineligible_files+1))
    done
  done < <(q "SELECT hex(revision), before_tree, after_tree, attribution_kind, coalesce(attribution_scope_id, '') FROM mutation_trace_events WHERE worktree_id = '$wt' ORDER BY revision")
  cursor=$(q "SELECT cursor_tree FROM mutation_trace_worktrees WHERE worktree_id = '$wt'")
  [ -n "$prev" ] && [ "$prev" != "$cursor" ] && bad_chain=$((bad_chain+1))
done
dups=0; for f in "${!seen[@]}"; do [ "${seen[$f]}" -gt 1 ] && dups=$((dups+1)); done
check "cursor chain breaks" $bad_chain 0
check "written files observed in events" ${#seen[@]} 106
check "files observed more than once" $dups 0
check "files exclusively attributed to the wrong scope" $bad_attr 0
check "files in ineligible intervals" $ineligible_files 0
echo "  attribution mix: $(q "SELECT attribution_kind || '=' || count(*) FROM mutation_trace_events GROUP BY attribution_kind" | tr '\n' ' ')"
exit $fail
