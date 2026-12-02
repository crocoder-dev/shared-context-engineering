---
description: "Audit and reconcile durable repository context"
argument-hint: ""
agent: "Shared Context Code"
entry-skill: "sce-audit-context"
skills:
  - "sce-audit-context"
---

Invoke the `sce-audit-context` skill exactly once with `$ARGUMENTS`.
The skill owns the complete workflow, including all waits and same-session resume
behavior. Do not invoke any phase skill or sequence workflow steps in this command.
