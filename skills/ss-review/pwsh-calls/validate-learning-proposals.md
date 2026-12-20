# Stage 1: validate learning proposals

[`../schemas/learning-workflow.schema.json`](../schemas/learning-workflow.schema.json)
defines the complete v1 proposal document under
`#/$defs/learningProposals`. Every proposal uses the same camelCase fields as
the native `LearningProposal` contract.

```text
ss-ai workflow validate-learning-proposals --path "{{PROPOSALS_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `PROPOSALS_PATH` | Absolute `learning-proposals.json` v1 path. |

Complete example:

<!-- contract: schemas/learning-workflow.schema.json#/$defs/learningProposals -->
```json
{
  "schemaVersion": 1,
  "sessionState": "C:\\reviews\\review-001",
  "sourceSnapshotPath": "C:\\reviews\\review-001\\instruction-source-snapshot.json",
  "snapshotIdentity": "snapshot-001",
  "reviewedRepositoryPath": "C:\\src\\reviewed-project",
  "skillRepositoryPath": "C:\\src\\ss-ai",
  "proposals": [
    {
      "proposalId": "skill-review-instructions",
      "targetRepository": "C:\\src\\ss-ai",
      "targetFilePath": "C:\\src\\ss-ai\\skills\\ss-review\\data-guides\\review-coverage.md",
      "sourceKind": "skill",
      "causalRationale": "Reviewers omitted chapter provenance because the existing guidance did not require it in the handoff.",
      "minimalEdit": "Require every chapter handoff to retain complete source provenance."
    }
  ]
}
```

Stop on any error. On success, retain the returned `proposalsSha256` and every
`proposalId`/`proposalSha256` pair. Present only the validated proposal data for
user approval. The document supplies `reviewedRepositoryPath` when reviewed
repository learning is possible and supplies `skillRepositoryPath` when any
proposal has `sourceKind: skill`. These digests bind the later approved plan to
the exact presented proposals.
