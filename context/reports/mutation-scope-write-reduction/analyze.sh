#!/usr/bin/env bash
# usage: analyze.sh <run-dir> <phase> <tool-executions>
R=$1 PH=$2 N=$3
awk -v n="$N" -v ph="$PH" '
  $2=="autocommit" { if ($4 ~ /^err=/) { busy++; txa++ } else { split($4,a,"="); ws++; rows+=a[2]; txa++; if (a[2]==0) noop++ } }
  $2=="txnstmt"    { split($4,a,"="); ws++; rows+=a[2] }
  $2=="txn" && $3 ~ /^stmts/ { txa++; if ($4=="applied=false") cas++ }
  $2=="txn" && $3=="failed"  { txa++; if ($4=="retryable=true") busy++ }
  $2=="txn" && $3=="begin_failed" { txa++; busy++ }
  $2=="worktree_lock" { lock++ }
  END { printf "%-10s write_stmts/exec=%.2f rows/exec=%.2f noop_writes/exec=%.2f txn_attempts/exec=%.2f busy=%d cas_conflicts=%d lock_contended=%d (totals: stmts=%d rows=%d txns=%d)\n",
        ph, ws/n, rows/n, noop/n, txa/n, busy, cas, lock, ws, rows, txa }' "$R/probe-$PH.log"
