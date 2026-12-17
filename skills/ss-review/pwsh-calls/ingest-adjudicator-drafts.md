# Stage 1: ingest bounded adjudicator drafts

```text
ss-ai workflow ingest-adjudicator-drafts --candidates-path "{{CANDIDATES_PATH}}" --plan-path "{{PLAN_PATH}}" --pending-reconciliation-path "{{PENDING_RECONCILIATION_PATH}}" --draft-path "{{DRAFT_PATH}}" [--draft-path "{{ADDITIONAL_DRAFT_PATH}}"] [--allow-reconciled]
```

| Placeholder | Description |
| --- | --- |
| `CANDIDATES_PATH` | Absolute immutable `merge-candidates.json` path. |
| `PLAN_PATH` | Absolute initialized `merge-plan.json` path. |
| `PENDING_RECONCILIATION_PATH` | Absolute path receiving the structured buffered-draft manifest. |
| `DRAFT_PATH` | Absolute completed adjudicator `outcome.json`; its sibling `assignment.json` binds authority. |
| `ADDITIONAL_DRAFT_PATH` | Another completed draft from the same candidate plan. Repeat `--draft-path` as needed. |
| `--allow-reconciled` | Authorizes one complete coordinator-reconciled draft whose component is already present in the pending manifest. Omit for ordinary worker drafts. |

The command validates every draft and its sibling assignment before publishing.
It atomically appends only independent bounded-component outcomes to the merge
plan. `autoIngestedCount` reports drafts that added new plan outcomes;
`bufferedConflictCount` reports drafts that require coordinator
reconciliation; `pendingReconciliationPath` names their structured manifest.
The manifest retains entries from every preceding ingestion.

To complete a buffered component, write one strict
`MergeClusterOutcomeFile` beside one of its buffered `assignment.json` files.
Its `clusterIndices` must cover the complete component recorded in the pending
manifest, and its `outcomes` must resolve that complete component. Rerun this
command with that draft and `--allow-reconciled`. A successful run commits the
exact validated outcomes to the merge plan and removes the reconciled component
from the pending manifest while retaining a digest-bound reconciliation receipt.
An exact retry acknowledges the committed result with
`autoIngestedCount: 0`. Native ingestion rejects retries whose assignment path,
complete cluster set, or canonical outcomes differ from the receipt. Stop on
any validation, authority, or plan-conflict error without coordinating a prose
reconstruction.
