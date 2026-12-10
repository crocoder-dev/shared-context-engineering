# Control Plane remote payload contract (vendored)

This directory holds a test-only copy of the remote payload contract that the
Control Plane accepts from `sce sync`. The checker in
`cli/src/services/agent_trace_export/control_plane_contract.rs` reads it. No
production code reads these files.

## Source

- Repository: `crocoder-dev/control-plane`, pull request #224.
- Commit: `56b057f62a9af90e3eea6abf737703e940436c17` (`56b057f`). This commit
  amends the PR head `b1501e95`. The four fixture files are identical in both
  commits.
- Decision: `context/decisions/2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md`
  in the Control Plane repository. SCE uploads approved metadata (class M) and
  approved sensitive content (class S) automatically, with no setting.

| File | Origin |
|---|---|
| `agent_observations_extended.jsonl` | `apps/event-dwh-transformer/fixtures/agent_observations_extended.jsonl`, copied byte for byte |
| `agent_observations_new_types.jsonl` | `apps/event-dwh-transformer/fixtures/agent_observations_new_types.jsonl`, copied byte for byte |
| `sce_conversation_parts.jsonl` | `apps/event-dwh-transformer/fixtures/sce_conversation_parts.jsonl`, copied byte for byte |
| `sce_conversation_messages.jsonl` | `apps/event-dwh-transformer/fixtures/sce_conversation_messages.jsonl`, copied byte for byte |
| `remote-contract.json` | Transcribed by hand from `context/event-warehouse/sce-remote-payload-contract.md`, `sce-remote-part-contract.md`, `sce-remote-observation-contract.md`, and `apps/event-dwh-transformer/src/agent-observation-added-fields.ts` |

The fixture files are warehouse rows, not outbound rows. The parts and messages
fixtures use snake_case warehouse keys. Each observation fixture splits one
payload into `metadata_only` (class M) and `content` (class S) fields. The tests
convert each row to its outbound form before they check it.

## `remote-contract.json`

| Key | Content |
|---|---|
| `bounds` | ID, Long, Nested, Elements, and Payload bounds in bytes or elements, and the 512 UTF-16 code unit rule for existing observation strings. |
| `enums` | Named value sets that `membership` refers to. |
| `row_keys` | The outbound row keys of the `messages`, `parts`, and `agent_observations` streams. |
| `value_types` | Nested values: MCP server, background task, cron, permission suggestion and rule, and usage iteration. |
| `parts` | The tool part and prompt expansion part field tables, part types and statuses, part text bounds, the subagent response bound, and the part types whose upload is unchanged. |
| `observations` | Field tables of the existing and new observation types, and the types that require `agentId`. |
| `identities` | Message ID templates per part type and status with their roles, observation ID templates, and the historical local-only prefixes. |

A field rule has these keys:

- `kind`: `string`, `enum`, `integer`, `number`, `boolean`, `json`, `object`, or `array`. `ref` names a `value_types` entry instead.
- `required`, `class` (`M`, `S`, or `M+S`), `bound` (`id`, `long`, or `nested`), and `new`. A field without `new` is an existing field.
- `values` for a closed enum, `membership` for a documented set, `nullable` and `allow_empty` where the part contract allows `null` or an empty string, `only_true` for a flag that is present only when `true`, and `statuses` for an outcome field that only some tool statuses carry.
- `element` for an array and `fields` for an object.

Identity templates use the placeholders `<uuidv7>`, `<sha256>` (lowercase hex),
`<tool_use_id>` (equal to the part's `tool_use_id`), and `<agent_id>`.

## Checker rules

These rules interpret the contract where its text leaves a choice.

- Part bounds are SCE obligations. They apply to every field of a structured part.
- Byte, nested, and element bounds apply to new observation fields and to every field of a new type. Strings of existing observation fields keep the 512 UTF-16 code unit rule only.
- `Req*` fields are required.
- In an observation, a `null` optional field is the same as an absent field. In a part, `null` is valid only where the field is `nullable`.
- Permission mode membership is not enforced. The Control Plane transformer drops unknown values, and SCE bounds them as IDs.
- The payload bound fails a payload only when it holds a new S field, because the transformer drops only those fields. An over-bound `claude_model_usage` payload is valid. The payload size is measured on the stored form: the transformer stores each `json` field (`tool_input`) as one JSON text string, so escaping can grow it. The `tool_input` field bound uses the submitted value.
- The checker follows the contract and accepts `content_omitted: true`. SCE never sets it. The projection tests assert that separately.

## Updating

1. In a Control Plane checkout, find the commit that changes the contract.
2. Copy each fixture with `git show <commit>:apps/event-dwh-transformer/fixtures/<file>.jsonl > <file>.jsonl`.
3. Update `remote-contract.json` from the three contract documents and `agent-observation-added-fields.ts`. Where they disagree, follow the TypeScript and record the difference here.
4. Update the commit and source references in `remote-contract.json` and this README.
5. Run `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml control_plane_contract`.
