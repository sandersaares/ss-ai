# Semantic filter decisions

`filterDecision` uses the exact schema-version-3 contract. The worker names its
assigned `groupId`, records whether it inspected reviewed file contents, and
includes exactly one decision for every focus area in the manifest:

<!-- contract: schemas/workflow-data.schema.json#/$defs/filterDecision -->
```json
{
  "schemaVersion": 3,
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

The envelope has exactly `schemaVersion`, `groupId`, `inspectedFileContents`, and
`decisions`. Each decision has exactly `focusAreaId`, `relevant`, and `reason`.
Duplicates, omitted focus areas, unknown focus areas, blank reasons, and unknown
fields are errors. `inspectedFileContents` is `true` only when the worker read
any reviewed file body or reviewed diff to make its decision.

The assignment reserves `.attempt-<n>.json` in the group's output directory, but
the worker writes only its private draft to
`.attempt-<n>-assignment/draft.json`. A draft is not a recorded attempt and does
not make the group complete.

Persist the draft through
[`pwsh-calls/record-filter-decision.md`](../pwsh-calls/record-filter-decision.md)
using its immutable assignment. The native command validates the assignment,
draft, manifest identity, and complete decision coverage, then publishes the
draft exclusively to that assignment's reserved `attempt-<n>.json` while holding
the filter seal synchronization boundary. Re-recording the identical draft is
idempotent for the same assignment. A different draft at that reserved ordinal
is rejected. No decision can be recorded after `sealed-decisions.json` exists.

The file-backed `reviewFilter` manifest, each `filterDecision`, and
`sealedFilterDecisions` use schema version 3. The sealed record has exactly
`schemaVersion`, `focusAreas`, and `groups`. Each sealed focus area has
`focusAreaId` and `fileName`. Each sealed group has `groupId`, `files`,
`inspectedFileContents`, and `decisions`. Review work consumes only the sealed
record.
