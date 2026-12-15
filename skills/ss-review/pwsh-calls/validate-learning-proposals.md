# Stage 1: validate learning proposals

```text
ss-ai workflow validate-learning-proposals --path "{{PROPOSALS_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `PROPOSALS_PATH` | Absolute `learning-proposals.json` v1 path. |

Stop on any error. On success, retain the returned `proposalsSha256` and every
`proposalId`/`proposalSha256` pair. Present only the validated proposal data for
user approval. The document supplies `reviewedRepositoryPath` when reviewed
repository learning is possible and supplies `skillRepositoryPath` when any
proposal has `sourceKind: skill`. These digests bind the later approved plan to
the exact presented proposals.
