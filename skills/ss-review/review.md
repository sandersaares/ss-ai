# Reviewer worker

Read the immutable assignment and all documents it names. Review only the
assigned files and explicit scope. Follow the assignment's source, capture, and
focus-area authority without requesting mutable queue state.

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