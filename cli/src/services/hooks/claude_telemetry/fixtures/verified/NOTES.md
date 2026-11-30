# Verified record shapes

`compaction.jsonl` reproduces record shapes observed in local Claude Code 2.1.309
transcripts: an assistant record with the full `message.usage` metadata, a
`stop_hook_summary` system record, a `compact_boundary` system record, its compact
summary user record, and a `turn_duration` system record. Only key names,
enumerated values, and numeric values were kept. Every identifier is synthetic,
and every free-text value is the `[scrubbed]` placeholder.
