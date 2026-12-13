```text
ss-ai workflow update-focus-area-expansion --session-state "{{PREPARATION_STATE}}" --operation "{{OPERATION}}" --input-path "{{INPUT_PATH}}" --reference-id "{{REFERENCE_ID}}"
```

| Placeholder | Value |
| --- | --- |
| `PREPARATION_STATE` | Generation-specific `sessionState` returned by begin, containing both source roots. |
| `OPERATION` | `initialize`, `register`, `complete`, `fail`, `read`, or `finalize`. |
| `INPUT_PATH` | Absolute `referenceInput` draft for Register or `referenceResult` draft for Complete/Fail; otherwise omit this argument. |
| `REFERENCE_ID` | Reference to query with `read`; omit for other operations or an aggregate-only read. |

Read the result shape defined in `data-guides/focus-areas.md`. Pass queried contexts to
categorization workers. On failure, correct the draft or unresolved reference
before continuing; never replace the manifest manually. A `complete` operation
replaces the full `outputs` list for its `referenceId`, so include every
whole-file or section claim that reference still owns. Distinct section imports
of the same target file use fragment-qualified reference URIs such as
`target#section`; they remain separate reference identities instead of
overwriting the full range claimed by a whole-file reference. Only the
preparation agent writes the manifest; expansion workers return drafts.
