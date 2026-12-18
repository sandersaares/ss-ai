# Stage 1: validate a chapter-categorization assignment

Create a typed `ChapterCategorizationAssignment` v2 file with the generation
identity, worker ID, output path, generation-local source snapshot, expansion
manifest, format guide, and frozen chapter specifications. The complete strict
wire contract is
[`../schemas/focus-area-leaf.schema.json`](../schemas/focus-area-leaf.schema.json).

Complete v2 example:

```json
{
  "schemaVersion": 2,
  "skillRoot": "C:\\src\\ss-ai\\skills\\ss-review",
  "executable": "C:\\tools\\ss-ai.exe",
  "errorRecoveryPath": "C:\\src\\ss-ai\\skills\\ss-review\\error-recovery.md",
  "generationId": "generation-001",
  "preparationState": "C:\\reviews\\review-001\\focus-area-preparation",
  "workerId": "chapter-worker-001",
  "outputPartPath": "C:\\reviews\\review-001\\focus-area-preparation\\focus-area-parts\\chapter-worker-001.json",
  "sourceSnapshotPath": "C:\\reviews\\review-001\\focus-area-preparation\\instruction-source-snapshot.json",
  "expansionManifestPath": "C:\\reviews\\review-001\\focus-area-preparation\\focus-area-expansion-status.json",
  "formatGuidePath": "C:\\src\\ss-ai\\skills\\ss-review\\focus-area-format.md",
  "mapSchemaPath": "C:\\src\\ss-ai\\skills\\ss-review\\schemas\\focus-area-map.schema.json",
  "validateMapRecipePath": "C:\\src\\ss-ai\\skills\\ss-review\\pwsh-calls\\validate-focus-area-map.md",
  "chapters": [
    {
      "chapterId": "chapter-001",
      "sourcePath": "instructions\\review.md",
      "startLine": 10,
      "endLine": 24,
      "frontmatter": "appliesTo: \"**/*.rs\"\npriority: high",
      "enclosingScopeDeclarations": [
        "Apply this chapter to Rust files in the reviewed repository."
      ],
      "contentSpan": {
        "root": "instruction-set-raw",
        "path": "instructions/review.md",
        "startLine": 10,
        "endLine": 24
      },
      "canonicalSources": null,
      "requiresExplicitSourceMapping": true,
      "frontmatterSpan": null,
      "structuralPreambleSpan": null,
      "extractedApplyToGlobs": [],
      "necessaryPathScopeCandidate": null,
      "knownReferenceAlternatives": [],
      "expandedOnly": false
    }
  ]
}
```

```text
ss-ai workflow validate-focus-area-leaf --stage chapter-categorization --session-state "{{PREPARATION_STATE}}" --assignment-path "{{ASSIGNMENT_PATH}}" --skill-root "{{SKILL_ROOT}}"
```

| Placeholder | Description |
| --- | --- |
| `PREPARATION_STATE` | Absolute active focus-area generation directory. |
| `ASSIGNMENT_PATH` | Absolute typed chapter-categorization assignment path. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |

Stop if validation reports an invalid path, generation, line range, reference,
or chapter. The assignment must bind canonical `skillRoot`, `executable`,
`errorRecoveryPath`, `formatGuidePath`, `mapSchemaPath`, and
`validateMapRecipePath`; `formatGuidePath` identifies
`focus-area-format.md`. On success, use the returned `dispatchPrompt` unchanged
and retain `assignmentPath` and `chapterCount`. The leaf reads the assignment
directly with `view` and uses only those bound bootstrap paths. After the worker exits, independently
validate its durable output part and assignment coverage before replacement or
map assembly.

# Reference-expansion assignments

Validate a prepared `ReferenceExpansionAssignment` v2 before dispatch:

```text
ss-ai workflow validate-focus-area-leaf --stage reference-expansion --session-state "{{PREPARATION_STATE}}" --assignment-path "{{ASSIGNMENT_PATH}}" --skill-root "{{SKILL_ROOT}}"
```

The validator rejects an assignment unless `sourceRoot`, `pinnedCommit`, and
`sourceGeneration` exactly match the session's currently verified
`review-source.json`. A missing review source requires all fields to be `null`;
an existing review source requires `sourceRoot` and `sourceGeneration`, with
`pinnedCommit` set only for pinned sources. Use the dispatch prompt returned by
the preparer unchanged after this validation.
