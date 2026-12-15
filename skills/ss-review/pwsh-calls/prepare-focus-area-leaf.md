# Stage 1: prepare a reference-expansion assignment

```text
ss-ai workflow prepare-focus-area-leaf --stage reference-expansion --session-state "{{PREPARATION_STATE}}" --reference-id "{{REFERENCE_ID}}" --skill-root "{{SKILL_ROOT}}" --output-path "{{RESULT_OUTPUT_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `PREPARATION_STATE` | Absolute active focus-area generation directory. |
| `REFERENCE_ID` | Registered reference identifier from `focus-area-expansion-status.json`. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `RESULT_OUTPUT_PATH` | Absolute destination for the leaf's typed result draft, represented as `resultOutputPath` in the assignment. |

The command validates the registered reference and generation-local
instruction snapshot, then returns `assignmentPath` and a constant-size
`dispatchPrompt`. The native preparer independently allocates the immutable
`assignmentPath`; dispatch the returned `dispatchPrompt` using that returned
path, and do not construct an assignment path from `--output-path`. The
assignment binds canonical `skillRoot`, `executable`,
`errorRecoveryPath`, `workflowDataPath`, `focusAreasGuidePath`, and
`expansionRecipePath` fields. Dispatch that prompt unchanged to one
`ss-review-prep` leaf; the leaf reads the assignment directly with `view` and
uses only those bound bootstrap paths.
The leaf result is not complete until its durable draft independently passes
the stage's result validation and the owner applies it with the expansion
command.
