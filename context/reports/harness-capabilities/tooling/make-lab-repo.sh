#!/usr/bin/env bash
# Creates the synthetic experiment repository shared by all harness capability
# experiments. Contains no real project data. Usage: make-lab-repo.sh <dir>
set -euo pipefail

target="${1:?usage: make-lab-repo.sh <dir>}"
tooling_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[[ -e "$target" ]] && { echo "refusing to reuse existing path: $target" >&2; exit 2; }
mkdir -p "$target"
cd "$target"

git init -q -b main
git config user.name "Harness Lab"
git config user.email "lab@example.invalid"
git remote add origin "https://example.invalid/sce-research/harness-lab.git"

mkdir -p src tests context/plans lab-skills/lab-echo mcp
cat >README.md <<'EOF'
# harness-lab

Synthetic repository for SCE harness capability experiments.
EOF
cat >AGENTS.md <<'EOF'
# Lab instructions

This is a synthetic experiment repository. Keep changes minimal and do exactly
what the prompt asks. Never touch files outside this repository.
EOF
cp AGENTS.md CLAUDE.md
printf 'hello\n' >src/greeting.txt
cat >src/math.sh <<'EOF'
#!/usr/bin/env bash
add() { echo $(($1 + $2)); }
EOF
cat >tests/run.sh <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../src/math.sh"
[[ "$(add 2 3)" == "5" ]] && echo "PASS add"
EOF
cat >tests/fail.sh <<'EOF'
#!/usr/bin/env bash
echo "FAIL intentional" >&2
exit 3
EOF
chmod +x src/math.sh tests/run.sh tests/fail.sh
cat >context/overview.md <<'EOF'
# Overview

Synthetic SCE context for harness capability experiments. `src/math.sh`
exposes `add`; `tests/run.sh` checks it.
EOF
cat >context/context-map.md <<'EOF'
# Context map

- `context/overview.md`
EOF

# Harness-neutral skill source. Experiments copy it into each harness's skill
# discovery directory (.claude/skills, .agents/skills, .opencode/skills, .pi/skills).
cat >lab-skills/lab-echo/SKILL.md <<'EOF'
---
name: lab-echo
description: Lab-only skill. Use ONLY when the user explicitly asks for the lab echo skill.
---

When invoked, run the shell command `echo LAB_ECHO_SKILL_RAN` exactly once and
reply with the single word `echoed`.
EOF

cp "$tooling_dir/lab-mcp-server.ts" mcp/lab-mcp-server.ts

git add -A
git commit -q -m "lab: initial synthetic repository"
echo "$target"
