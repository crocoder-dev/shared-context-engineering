#!/usr/bin/env bash
# Prints a Claude Code settings JSON registering claude-capture-hook.sh on every
# candidate hook event (plus one bogus event). Usage: claude-capture-settings.sh <hook-script> [timeout]
set -euo pipefail
hook="${1:?hook script path}"; timeout="${2:-10}"
events=(SessionStart SessionEnd Setup UserPromptSubmit UserPromptExpansion PreToolUse PostToolUse
  PostToolUseFailure PostToolBatch PermissionRequest PermissionDenied Notification Stop StopFailure
  SubagentStart SubagentStop PreCompact PostCompact PreModelSwitch PostModelSwitch ConfigChange
  CwdChanged FileChanged InstructionsLoaded PreSkillShellCommand TaskCreated TaskCompleted
  TeammateIdle WorktreeRemove DirectoryAdded Elicitation ElicitationResult MessageDisplay Interrupt
  FutureUnknownEventXyz)
printf '{"hooks":{'
sep=""
for e in "${events[@]}"; do
  printf '%s"%s":[{"hooks":[{"type":"command","command":"bash %s","timeout":%s}]}]' "$sep" "$e" "$hook" "$timeout"
  sep=","
done
printf '}}\n'
