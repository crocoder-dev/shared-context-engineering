#!/usr/bin/env bash
# Sanitizes captured harness payloads before they are committed as fixtures.
# Replacements are consistent across every file of one invocation, so
# relationships between paths stay intact. Identifiers (session, tool-call,
# message IDs) are random per run and are preserved unchanged.
#
# Usage: sanitize.sh --lab <lab-root> [--home <fake-home>] <file>...  (in place)
set -euo pipefail

lab=""
fake_home=""
files=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --lab) lab="$2"; shift 2 ;;
    --home) fake_home="$2"; shift 2 ;;
    *) files+=("$1"); shift ;;
  esac
done
[[ -n "$lab" && ${#files[@]} -gt 0 ]] || { echo "usage: sanitize.sh --lab <dir> [--home <dir>] <file>..." >&2; exit 2; }

user_name="$(id -un)"
host_name="$(hostname)"
real_home="$HOME"

esc() { printf '%s' "$1" | sed -e 's/[]\/$*.^[]/\\&/g'; }

args=()
[[ -n "$fake_home" ]] && args+=(-e "s/$(esc "$fake_home")/<FAKE_HOME>/g")
args+=(
  -e "s/$(esc "$lab")/<LAB>/g"
  -e "s/$(esc "$real_home")/<HOME>/g"
  -e "s/$(esc "$host_name")/<HOST>/g"
  -e "s/\b$(esc "$user_name")\b/<USER>/g"
  -e 's/[A-Za-z0-9._%+-]\+@[A-Za-z0-9.-]\+\.[A-Za-z]\{2,\}/<EMAIL>/g'
  -e 's/\(sk-ant-\|sk-proj-\|sk-\|ghp_\|gho_\|xox[bp]-\)[A-Za-z0-9_-]\{8,\}/<REDACTED_TOKEN>/g'
  -e 's/\("\(access_token\|refresh_token\|id_token\|api_key\|apiKey\|authorization\|Authorization\)"[[:space:]]*:[[:space:]]*"\)[^"]*"/\1<REDACTED>"/g'
)
sed -i "${args[@]}" "${files[@]}"

# Fail loudly if anything credential-shaped survived.
if grep -nE 'sk-ant-|sk-proj-|Bearer [A-Za-z0-9]|eyJ[A-Za-z0-9_-]{20,}\.' "${files[@]}"; then
  echo "sanitize.sh: credential-like content remains; inspect before committing" >&2
  exit 1
fi
