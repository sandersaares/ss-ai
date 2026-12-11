For a worker's completed draft:

```text
ss-ai workflow record-filter-decision --manifest-path "{{FILTER_MANIFEST_PATH}}" --assignment-path "{{ASSIGNMENT_PATH}}" --decision-path "{{DECISION_DRAFT_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `FILTER_MANIFEST_PATH` | Absolute `review-filter/manifest.json`. |
| `ASSIGNMENT_PATH` | Absolute worker assignment that binds this exact group. |
| `DECISION_DRAFT_PATH` | Absolute valid `filterDecision` draft. |

The command verifies the draft group against the assignment, validates complete
focus-area coverage and the five-hash snapshot, and writes the manifest's
generated decision target. It returns `groupId`, `decisionPath`, `relevantCount`,
`excludedCount`, `inspectedFileContents`, and `alreadyRecorded`. An identical
retry is accepted; conflicting content is an error.

Only the coordinator may repair an existing decision before sealing:

```text
ss-ai workflow record-filter-decision --manifest-path "{{FILTER_MANIFEST_PATH}}" --decision-path "{{DECISION_DRAFT_PATH}}" --replace --group-id "{{GROUP_ID}}"
```

| Placeholder | Description |
| --- | --- |
| `GROUP_ID` | Exact filter group whose pre-seal decision is being replaced. |

Do not use `--assignment-path` in repair mode. Once validation seals the filter,
all worker writes and repairs fail. On failure, preserve the draft and follow
[error recovery](../error-recovery.md).
