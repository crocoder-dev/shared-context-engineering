#!/usr/bin/env bash
# usage: run.sh <ID> <lab> <model> <prompt> [extra opencode args...]
. <LAB>/env.sh
id=$1; lab=$2; model=$3; prompt=$4; shift 4
d=$S/runs/$id; mkdir -p $d
export OC_PROBE_LOG=$d/cap.jsonl
: > $S/$(basename $lab)-mcp.log
cd $lab
date -u +%FT%T.%3NZ > $d/start
timeout 180 $OC run --standalone --print-logs --log-level debug --format json -m "$model" "$@" "$prompt" > $d/out.jsonl 2> $d/err.log
echo $? > $d/rc
cp $S/$(basename $lab)-mcp.log $d/mcp.log 2>/dev/null
echo "rc=$(cat $d/rc) cap=$(wc -l < $d/cap.jsonl 2>/dev/null) out=$(wc -l < $d/out.jsonl)"
