---
description: "Audit and reconcile durable repository context"
argument-hint: ""
allowed-tools: Read, Glob, Grep, Edit, Write, Question, Skill, Bash
---

Invoke the `sce-audit-context` skill exactly once with `$ARGUMENTS`.
The skill owns the complete workflow, including all waits and same-session resume
behavior. Do not invoke any phase skill or sequence workflow steps in this command.
