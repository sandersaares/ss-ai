# Machine-readable workflow data

Agents supply judgments and draft content, not serialization or state-management
code. Use the prepared commands to assemble persisted records. Do not patch JSON
documents with replacement strings, write temporary helper scripts, or invent
alternative property names.

For command failures, apply [error recovery](error-recovery.md): correct
orchestration mistakes and retry safe transient failures without weakening
validation or human decision gates.

`schemas/workflow-data.schema.json` defines named input and record schemas.
Commands validate drafts before writing and consumers validate stored records.
Use the exact fields, empty values, and versions defined by the assigned data
guide and schema. Unsupported versions require explicit new preparation or
reassessment, not silent migration.

Phase 2B uses the named `reviewerInput` and `reviewerAttempt` contracts from
`schemas/workflow-data.schema.json`.

Plain-text feedback, reference documents, overview prose, and personal compaction
notes remain text. Mechanical state does not live in those notes.

[`pwsh-calls/write-workflow-data.md`](pwsh-calls/write-workflow-data.md) uses `plan-write` for complete multi-item
drafts and retains `plan-initialize` plus `plan-append` for incremental plans.
`plan-write` validates the complete envelope before publishing the destination.
During Phase 5, shard-bound `plan-write` additionally validates exact assigned
finding coverage, policy-only verdicts, and non-empty trimmed reasons unless an
explicit partial subset is requested.

Phase 5 sharding uses these named machine-readable records:

- `classificationActivePass` activates one pass and binds its pass number,
  manifest, manifest digest, and decision journal.
- `classificationShardManifest` version 3 binds the active and historical
  scopes, artifact, review-work manifest, optional capture, canonical session
  state, verified source generation and identity, deduplicated used focus
  areas, bounded shard payloads, staging paths, and current audit identifiers.
  The corresponding `classificationActivePass` is also version 3.
- `classificationShardInput` is the complete, pretty-printed finding subset read
  by one worker. Each worker's private staged plan uses the
  `shardDecisionsInput` shape: a `decisions` array whose entries contain
  `findingId`, `decision`, and a nonempty `reason`.

Workers publish only their manifest-bound staged decisions plans. The
coordinator publishes those records to `audit-decisions.json` through the
shard-aware commit command under retained source and transaction locks. No worker or guide mutates the schema documents by
string replacement.
