For a worker's completed private draft, replace the placeholders and run:

```text
ss-ai workflow record-filter-decision --manifest-path "{{FILTER_MANIFEST_PATH}}" --assignment-path "{{ASSIGNMENT_PATH}}" --decision-path "{{DECISION_DRAFT_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `FILTER_MANIFEST_PATH` | Absolute `review-filter/manifest.json`. |
| `ASSIGNMENT_PATH` | Absolute assignment under `.attempt-<n>-assignment`. |
| `DECISION_DRAFT_PATH` | Absolute assignment draft at `.attempt-<n>-assignment/draft.json`. |

The command verifies that the draft path and reserved ordinal belong to the
immutable assignment, validates the complete version-3 `filterDecision`, and
publishes only to that assignment's `attempt-<n>.json`. It returns `groupId`,
`decisionPath`, `relevantCount`, `excludedCount`, `inspectedFileContents`, and
`alreadyRecorded`.

An identical retry for the same assignment returns `alreadyRecorded: true`.
Conflicting content, a different draft path, or a sealed filter is an error.
On failure, preserve the draft and follow [error recovery](../error-recovery.md).
