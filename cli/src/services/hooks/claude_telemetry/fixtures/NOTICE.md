<!--
SPDX-FileCopyrightText: Copyright 2026 Dash0 Inc.
SPDX-License-Identifier: Apache-2.0
-->

# Upstream transcript fixtures

The `*.jsonl` files in this directory are derived from the transcript test cases in
`internal/transcript/transcript_test.go` of <https://github.com/dash0hq/dash0-agent-plugin>,
pinned at commit `093fb794a98a04f935eb91d7865aac959cc35eb0` (release `v0.1.34`).
They were adapted: inline Go string literals became JSONL files, model identifiers
were added to some records, and free-text values were replaced with the `scrubbed`
placeholder. The upstream `LICENSE` (Apache-2.0) is
copied beside them as `LICENSE`.
