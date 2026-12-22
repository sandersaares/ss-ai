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
  "description": "1. First step.\n2. Second step.",
  "reasoning": "- Evidence first.\n- Conclusion second.",
  "consequence": "Observed consequence.\nAffected operation.",
  "recommendedAction": "```text\nChange the code.\nThen verify the behavior.\n```",
  "anchor": {"kind": "line", "path": "src/example.rs", "startLine": 1, "endLine": 1, "side": "right"},
  "impactedLocations": [{"path": "src/example.rs", "startLine": 1, "endLine": 1}],
  "references": []
}
```

## Writeup attempt envelope

Phase 2C writeup workers put the authored finding in this tool-owned envelope:

<!-- contract: schemas/workflow-data.schema.json#/$defs/writeupAttempt -->
```json
{
  "schemaVersion": 1,
  "finding": {
    "title": "A concise actionable title",
    "description": "1. First step.\n2. Second step.",
    "reasoning": "- Evidence first.\n- Conclusion second.",
    "consequence": "Observed consequence.\nAffected operation.",
    "recommendedAction": "```text\nChange the code.\nThen verify the behavior.\n```",
    "anchor": {"kind": "line", "path": "src/example.rs", "startLine": 1, "endLine": 1, "side": "right"},
    "impactedLocations": [{"path": "src/example.rs", "startLine": 1, "endLine": 1}],
    "references": []
  }
}
```

Write the envelope to the exact `outputs/<writeup-id>/attempt-<n>.json`
assigned to this launch. Do not edit the writeup manifest or the findings
index. Never replace another attempt. A late retry uses a new ordinal and
cannot alter an accepted aggregate.