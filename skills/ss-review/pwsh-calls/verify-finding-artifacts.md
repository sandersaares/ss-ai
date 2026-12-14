```text
ss-ai workflow validate-review-work --artifact-directory "{{SESSION_STATE}}/findings" --manifest-path "{{MANIFEST_PATH}}" --phase detection|writeups
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `MANIFEST_PATH` | Absolute `manifestPath` returned by work initialization. The command reads all expected reviewers directly from this immutable coverage record. |

Use `--phase detection` as the Phase 2B→2C barrier. It verifies dispatch-queue
exhaustion, shard coverage, sealed-filter ownership, and
`detectionStatus: "complete"` with no failure for every expected reviewer.
Pending writeups may remain pending at this gate.

Use `--phase writeups` (the default) as the Phase 2C→3 barrier. It includes
every detection check and additionally verifies that every pending writeup is
materialized, has one matching receipt, and references an existing finding or
removed finding. It rejects interrupted receipt-before-journal states until
the same staged payload is replayed.

The JSON result reports `phase`, `isValid`, `pendingWriteupCount`, `errors`,
`missingReviewers`, `incompleteReviewers`, `failedReviewers`, and
`unexpectedReviewers`. A nonzero exit or `isValid: false` blocks the next
phase. Repair inconsistent state through the phase-specific recovery path and
never replace the manifest or journal with a list reconstructed from
conversation history.
