# Stage 1: project Phase 9 learning evidence

```text
ss-ai workflow learning-summary --session-state "{{SESSION_STATE}}" --output-path "{{SESSION_STATE}}/learning-summary.json"
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review session-state or proactor review-state directory. |

The command atomically writes `learning-summary.json` and returns a bounded
JSON summary containing `schemaVersion`, `outputPath`, `hasLearningSignals`,
`signalCounts`, and `evidenceGaps`. Retain every evidence gap; it means the
summary cannot attest to absent history for that source.

Only after proactor Phase 8 identity validation, inspect
`hasLearningSignals`. When it is false and no user learning feedback or explicit
learning request exists, skip `learning-analysis-001`. Otherwise pass the full
learning-summary path to the Phase 9 worker.

On error apply [error recovery](../error-recovery.md). The output is
authoritative structured evidence; do not replace it with ad-hoc scans of the
underlying JSON files.
