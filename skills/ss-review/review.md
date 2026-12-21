# Reviewer worker

Read the immutable assignment and all documents it names. Review only the
assigned files and explicit scope. Follow the assignment's source, capture, and
focus-area authority without requesting mutable queue state.

Read shared Markdown documents through the assignment's `worker-document`
recipe and finish every page. Read the structured reviewer JSON directly from
`INPUT_PATH` with native file tools, using `view_range` or the bounded
`read-spill` recipe when the file is oversized. Do not register or page the
reviewer JSON as a shared-reading document.

The authoritative `INPUT_PATH` is a `reviewerInput` record:

<!-- contract: schemas/workflow-data.schema.json#/$defs/reviewerInput -->
```json
{
  "schemaVersion": 1,
  "assignedGroupIds": ["group-1"],
  "items": [
    {
      "groupId": "group-1",
      "files": [
        {
          "path": "C:/review/src/example.rs",
          "sizeBytes": 128,
          "change": "modified"
        }
      ]
    }
  ],
  "precursorExclusions": []
}
```

`assignedGroupIds`, `items[].files`, and `precursorExclusions` are required
inside `INPUT_PATH`. `items` may be empty when the shard is wholly excluded.
Collections supplied inline in the dispatch prompt as substitutes for this
file are input-contract errors; the structured collections inside `INPUT_PATH`
are authoritative.

Return one private attempt document:

<!-- contract: schemas/workflow-data.schema.json#/$defs/reviewerAttempt -->
```json
{
  "schemaVersion": 1,
  "reviewerId": "<manifest reviewer ID>",
  "excludedFiles": [],
  "assessments": []
}
```

`excludedFiles` contains only optional explicit per-file scope exclusions.
`assessments` contains free-form candidate issue records. An empty list means
that review completed with no candidate issue. Do not emit per-file `reviewed`
rows, batch receipts, repair identifiers, dispatch claims, or completion
journals.

Write to the exact `outputs/<reviewer-id>/attempt-<n>.json` path assigned to this
launch. Never replace another attempt file. Preserve stable finding evidence,
anchors, destinations, and source identifiers so native aggregation and later
writeup validation can verify the result.