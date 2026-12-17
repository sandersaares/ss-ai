```text
ss-ai workflow complete-review-detection --queue-path "{{FILE_GROUP_QUEUE}}" --inventory-path "{{FILE_INVENTORY}}" --file-groups-path "{{FILE_GROUPS}}" --artifact-path "{{ARTIFACT_PATH}}" --diagnostics-path "{{INPUT_DIAGNOSTICS}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `FILE_GROUP_QUEUE` | Absolute private file-group journal path. |
| `FILE_INVENTORY` | Immutable inventory snapshot path. |
| `FILE_GROUPS` | Immutable grouped-inventory snapshot path. |
| `ARTIFACT_PATH` | Absolute reviewer finding-artifact path. |
| `INPUT_DIAGNOSTICS` | Exact attempt-local `input-diagnostics.json` path bound by the worker assignment. |

Use this shard-scoped command after an already-exhausted open journal resumes,
or after targeted coverage repair finishes all assessment and writeup-enqueue
writes. It validates complete shard coverage and immutable source bindings,
then sets `detectionStatus: "complete"` and atomically records the attempt's
terminal completion timestamp without materializing pending
writeups. The command is idempotent for an already signed-off shard.

The JSON result names the reviewer queue, detection status, and bounded
`dispatchLedger` diagnostics when the review-work authority is present. Stop on
failure and apply [error recovery](../error-recovery.md); do not proceed to
Phase 2C until the Phase 2B manifest gate passes.
