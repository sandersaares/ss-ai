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
`expansionRecipePath` fields. It also binds `sourceRoot`, `pinnedCommit`, and
`sourceGeneration` from the currently verified `review-source.json`. These
fields are `null` when the session has no review source. When source authority
exists, the returned prompt carries the verified `SOURCE_ROOT`,
`SOURCE_GENERATION`, and applicable `PINNED_COMMIT` values. Before dispatch,
validate the returned assignment with `validate-focus-area-leaf.md` using
`--stage reference-expansion`. Dispatch the prompt unchanged to one
`ss-review-prep` leaf only after that validation succeeds; the leaf reads the
assignment directly with `view` and uses only those bound source and bootstrap
paths.

# Stage 2: validate the reference-expansion assignment

Run:

```text
ss-ai workflow validate-focus-area-leaf --stage reference-expansion --session-state "{{PREPARATION_STATE}}" --assignment-path "{{ASSIGNMENT_PATH}}" --skill-root "{{SKILL_ROOT}}"
```

| Placeholder | Description |
| --- | --- |
| `PREPARATION_STATE` | The same absolute active focus-area generation directory used above. |
| `ASSIGNMENT_PATH` | The `assignmentPath` returned by Stage 1. |
| `SKILL_ROOT` | The same absolute installed `ss-review` skill root used above. |

Stop on any validation error. On success, retain `assignmentPath` and dispatch
the preparer's returned prompt unchanged.

The leaf result is not complete until its durable draft independently passes
the stage's result validation and the owner applies it with the expansion
command.
