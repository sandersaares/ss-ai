```text
ss-ai workflow consolidate-findings --reviewer-directory "{{SESSION_STATE}}/findings" --candidates-path "{{SESSION_STATE}}/merge-candidates.json" --plan-path "{{SESSION_STATE}}/merge-plan.json" --draft-path "{{DRAFT_PATH}}" [--draft-path "{{ADDITIONAL_DRAFT_PATH}}"] --output-path "{{SESSION_STATE}}/findings.json" --manifest-path "{{MANIFEST_PATH}}" [--context-path "{{CONTEXT_PATH}}"]
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `MANIFEST_PATH` | Absolute review-work manifest path used for the Phase 2C writeup gate. |
| `CONTEXT_PATH` | Absolute capture path. Supply `--context-path` for a PR review; omit it when the review has no pull request. |
| `DRAFT_PATH` | Absolute private adjudicator output. Repeat for every assigned bounded unit. Omit only when the candidate plan is empty. |
| `ADDITIONAL_DRAFT_PATH` | Another assigned output from the same candidate plan. |

The command validates the Phase 2C writeup gate, every assigned output, and every
positive merge before writing `findings.json`. An explicit `{ "merges": [] }`
keeps all findings in that assignment separate. A missing, corrupt, or invalid
output fails without publishing `findings.json`. With `--context-path`, it
also validates every final finding's `followUp`, including a destination
inherited by a merge, against the capture. Split-component outputs that claim
the same source finding ID fail with the exact conflicting IDs.

On success, the command writes `findings.json` and emits `outputPath`,
`findingCount`, `mergedCount`, `carriedOverCount`, `candidateClusterCount`, and
`candidateClusterCount`. Do not continue with incomplete adjudication.
