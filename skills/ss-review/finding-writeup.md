# Finding writeup worker

Read the immutable writeup input and format one complete review finding. Preserve
its evidence, anchors, destination, and provenance. Validate source paths before
selecting impacted locations.

## Authored finding content

Use this bare authored finding object when a later stage needs finding content
without assigning workflow-owned fields:

<!-- contract: schemas/workflow-data.schema.json#/$defs/AuthoredFinding -->
```json
{
  "title": "A concise actionable title",
  "description": "The operation accepts invalid input and continues into the state transition.",
  "reasoning": "The source shows that validation is absent before the state transition, which allows the operation to proceed with invalid input.",
  "consequence": "The affected operation can process inconsistent state and produce an incorrect result.",
  "recommendedAction": "Validate the input before changing state, then verify that invalid input leaves the operation unchanged.",
  "anchor": {"kind": "line", "path": "src/example.rs", "startLine": 1, "endLine": 1, "side": "right"},
  "impactedLocations": [{"path": "src/example.rs", "startLine": 1, "endLine": 1}],
  "references": [{"text": "Design contract", "url": "https://example.invalid/design.md"}, {"text": "Internal policy section 2"}]
}
```

Write `description`, `reasoning`, `consequence`, and `recommendedAction` as
ordinary Markdown prose. Use fenced code blocks only for actual code, commands,
or literal snippets; never use them to wrap prose paragraphs.

Every `references` entry must be a `{"text": "...", "url"?: "..."}` object;
never use a bare string. Every `anchor.path` and `impactedLocations[].path`
must be a repository-relative path within the reviewed scope. Preserve
validated anchors from existing findings in later stages. Put out-of-scope
context in `reasoning` or `references`, not in location fields.

## Writeup attempt envelope

Phase 2C writeup workers put the authored finding in this tool-owned envelope:

<!-- contract: schemas/workflow-data.schema.json#/$defs/writeupAttempt -->
```json
{
  "schemaVersion": 1,
  "finding": {
    "title": "A concise actionable title",
    "description": "The operation accepts invalid input and continues into the state transition.",
    "reasoning": "The source shows that validation is absent before the state transition, which allows the operation to proceed with invalid input.",
    "consequence": "The affected operation can process inconsistent state and produce an incorrect result.",
    "recommendedAction": "Validate the input before changing state, then verify that invalid input leaves the operation unchanged.",
    "anchor": {"kind": "line", "path": "src/example.rs", "startLine": 1, "endLine": 1, "side": "right"},
    "impactedLocations": [{"path": "src/example.rs", "startLine": 1, "endLine": 1}],
    "references": [{"text": "Design contract", "url": "https://example.invalid/design.md"}, {"text": "Internal policy section 2"}]
  }
}
```

Every `anchor.path` and `impactedLocations[].path` must exist in the reviewed
`file-inventory.json`. Put out-of-inventory context in `reasoning` or
`references`, not in location fields.

Write the envelope to the exact `outputs/<writeup-id>/attempt-<n>.json`
assigned to this launch. Write `OUTPUT_PATH` directly with `create` (or
`apply_patch`) and finish; do not call `review-status` or `--help`. Do not edit
the writeup manifest or the findings index. Never replace another attempt. A
late retry uses a new ordinal and cannot alter an accepted aggregate.