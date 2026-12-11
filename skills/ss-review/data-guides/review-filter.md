# Semantic filter decisions

`filterDecision` uses schema version 1. The worker copies the five-hash
`filterSnapshot` from the filter manifest without changing it, names its
assigned `groupId`, records whether it inspected reviewed file contents, and
includes exactly one decision for every focus area in the manifest:

```json
{
  "schemaVersion": 1,
  "filterSnapshot": {
    "inventorySha256": "COPY THE MANIFEST DIGEST",
    "fileGroupsSha256": "COPY THE MANIFEST DIGEST",
    "focusAreasSha256": "COPY THE MANIFEST DIGEST",
    "scopeSha256": "COPY THE MANIFEST DIGEST",
    "overviewSha256": "COPY THE MANIFEST DIGEST"
  },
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
Duplicates, omitted focus areas, unknown focus areas, blank reasons, unknown
fields, and snapshots that differ from the manifest are errors.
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

Sealing accepts only an exhausted `group-queue.json`, intact five-hash input
snapshots, an intact catalog, and complete valid decisions for every group.
The resulting `sealedFilterDecisions` record has schema version 1 and binds the
same snapshot, focus-area identities, exact group files, inspection flags, and
all pair decisions. Review work consumes only this sealed record.
