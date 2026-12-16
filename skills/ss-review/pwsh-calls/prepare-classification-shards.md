Prepare one immutable pass of policy-classification shards from the current
consolidated findings and decision journal:

```text
ss-ai workflow audit-prepare-classification-shards --session-state "{{SESSION_STATE}}" --artifact-path "{{SESSION_STATE}}/findings.json" --decisions-path "{{SESSION_STATE}}/audit-decisions.json" --manifest-path "{{MANIFEST_PATH}}" --scope-path "{{SCOPE_PATH}}" --context-path "{{CONTEXT_PATH}}" --output-directory "{{SESSION_STATE}}/classification-shards" --max-items 20 --max-bytes 65536
```

Omit `--context-path "{{CONTEXT_PATH}}"` for a review that has no pull-request
capture. Do not omit `--scope-path`: Phase 5 binds to the active immutable scope
snapshot retained by the coordinator.

Placeholders to replace:

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute session-state directory for this review. |
| `MANIFEST_PATH` | Absolute path to the Phase 2 `review-work/manifest.json`. |
| `SCOPE_PATH` | Absolute path to the active immutable scope snapshot for Phase 5. |
| `CONTEXT_PATH` | Absolute path to the active checked pull-request capture; omit the argument when no capture exists. |

The command publishes one fresh `pass-NNN` directory, its shard manifest, and
`classification-shards/active-pass.json`. A pass contains at most 20 findings
per shard and targets at most 65,536 serialized bytes per shard. A finding that
cannot fit alone becomes an oversized singleton. A complete pass with no
unclassified findings contains an empty `shards` array.
Schema version 2 binds the canonical `sessionState`, verified source kind,
root, generation and pinned commit, and digests for both the historical
`review-work` scope and active classification scope.

The command returns the shard manifest when it fits inline. If the response has
`"delivery": "file"`, read the complete JSON with bounded `view_range` calls or:

```text
ss-ai read-spill --path "{{SPILL_PATH}}" --offset {{OFFSET}}
```

| Placeholder | Description |
| --- | --- |
| `SPILL_PATH` | Absolute spill path from the command response. |
| `OFFSET` | UTF-8 byte offset returned by `ss-ai read-spill`, starting at zero. |

Continue reading spill offsets until complete. Record the returned manifest's
`passId` and `activePassPath`. Read `active-pass.json` at `activePassPath`,
verify that its `passId` matches the prepared pass, and read the shard manifest
path from its `manifestPath` field. Recheck that active-pass identity before
dispatching a shard worker and before committing a staged shard. Do not use a
shard manifest from a retired pass.

Then use the returned manifest's `shards`, `usedFocusAreaPaths`, `isComplete`,
`remainingCount`, and `auditFindingIds` fields. On an error, apply [error
recovery](../error-recovery.md).
