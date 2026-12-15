# Stage 1: validate a chapter-categorization assignment

Create a typed `ChapterCategorizationAssignment` v1 file with the generation
identity, worker ID, output path, generation-local source snapshot, expansion
manifest, format guide, and frozen chapter specifications.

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
