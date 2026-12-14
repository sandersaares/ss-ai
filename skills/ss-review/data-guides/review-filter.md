# Semantic filter decisions

`filterDecision` uses schema version 2. The worker names its assigned `groupId`,
records whether it inspected reviewed file contents, and includes exactly one
decision for every focus area in the manifest:

```json
{
  "schemaVersion": 2,
  "groupId": "group-001",
  "inspectedFileContents": false,
  "decisions": [
    {
      "focusAreaId": "focus-001",
      "relevant": true,
      "reason": "The group contains PowerShell modules covered by this focus area."
    }
  ]
}
```

`focusAreaId`, `relevant`, and `reason` are required for each decision.
Duplicates, omitted focus areas, unknown focus areas, blank reasons, and unknown
fields are errors.
`inspectedFileContents` is `true` only when the worker read any reviewed file
body or reviewed diff to make its decision.

The coordinator `filterGroups` queue uses schema version 2 with `items` and
`claimed`. Batch preparation moves a group from `items` to `claimed`, records
its `decisionPath`, and persists the fresh deterministic `attemptName`, absolute
attempt directory, absolute assignment path, and claim time before task launch.
Single-item `next-review-item` claims retain null attempt fields. A replacement
assignment updates the existing claim in place; it never dequeues or claims the
group again.

A worker records through
`pwsh-calls/record-filter-decision.md` with its immutable assignment path.
Normal writes are write-once: replaying an identical decision returns the
original receipt, while a different payload fails. The coordinator may replace
a decision before sealing only through the explicit `--replace --group-id`
repair form. No decision can change after `sealed-decisions.json` exists.

Sealing accepts only an exhausted `group-queue.json`, a readable catalog, and
complete valid decisions for every group. The resulting `sealedFilterDecisions`
record has schema version 2 and contains the focus-area identities, exact group
files, inspection flags, and all pair decisions. Review work consumes only this
sealed record.
