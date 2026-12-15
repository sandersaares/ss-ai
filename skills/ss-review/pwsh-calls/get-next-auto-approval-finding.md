```text
ss-ai workflow audit-poll-classification --artifact-path "{{SESSION_STATE}}/findings.json" --decisions-path "{{SESSION_STATE}}/audit-decisions.json"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |

The command emits a single JSON object with `isComplete`, `remainingCount`, `finding`, and `auditFindingIds`. `finding` is the next full finding with no recorded classification or audit verdict, in artifact order, or null when none remain. `remainingCount` includes the returned finding. The command is read-only: it returns the same finding until a decision is recorded.

If stdout has `"delivery": "file"`, read the complete spilled JSON with bounded
`view_range` calls or:

```text
ss-ai read-spill --path "{{SPILL_PATH}}" --offset {{OFFSET}}
```

| Placeholder | Description |
| --- | --- |
| `SPILL_PATH` | Absolute spill path from the polling response. |
| `OFFSET` | UTF-8 byte offset returned by `ss-ai read-spill`, starting at zero. |

Continue until the spill is complete; do not act on a truncated descriptor as
the polling result. Phase 5 always executes this command as its final
completeness gate, including passes that prepared zero shards.

`auditFindingIds` lists live findings with no decision or with `needs-audit`, not rejected or dropped findings. After phase 5 verifies `isComplete`, phase 6 uses these identifiers for human presentation. On a direct return to phase 6, unclassified new findings in this list require the user's decision too; do not rerun policy classification.

A missing decision log means nothing has been classified yet. Missing findings or invalid input are errors, not completion. On an error, apply [error recovery](../error-recovery.md) before continuing.
