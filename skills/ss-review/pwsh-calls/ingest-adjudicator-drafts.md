# Stage 1: ingest bounded adjudicator drafts

```text
ss-ai workflow ingest-adjudicator-drafts --candidates-path "{{CANDIDATES_PATH}}" --plan-path "{{PLAN_PATH}}" --draft-path "{{DRAFT_PATH}}" [--draft-path "{{ADDITIONAL_DRAFT_PATH}}"]
```

| Placeholder | Description |
| --- | --- |
| `CANDIDATES_PATH` | Absolute immutable `merge-candidates.json` path. |
| `PLAN_PATH` | Absolute initialized `merge-plan.json` path. |
| `DRAFT_PATH` | Absolute completed adjudicator `outcome.json`; its sibling `assignment.json` binds authority. |
| `ADDITIONAL_DRAFT_PATH` | Another completed draft from the same candidate plan. Repeat `--draft-path` as needed. |

Supply every completed assignment output in one invocation. The command
validates each sibling assignment and requires exact coverage of every candidate
cluster. It accepts `{ "merges": [] }` as an explicit keep-all-separate result.
It atomically writes all positive merges to an empty merge plan and reports
`ingestedDraftCount` and `mergeCount`.

The command rejects a missing, corrupt, or invalid output. When split units
claim the same source finding ID, it reports every overlapping ID and writes no
merge plan entries. Resolve the conflict in the private outputs and rerun the
single aggregation.
