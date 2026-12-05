```text
ss-ai workflow consolidate-findings --reviewer-directory "{{SESSION_STATE}}/findings" --candidates-path "{{SESSION_STATE}}/merge-candidates.json" --plan-path "{{SESSION_STATE}}/merge-plan.json" --output-path "{{SESSION_STATE}}/findings.json"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |

The command validates candidate IDs and every plan outcome before writing
`findings.json`. It also requires an outcome for every candidate cluster. If
adjudication is incomplete, the error reports the unadjudicated cluster indices
and finding IDs. Append an independent missed cluster's outcome with
`ss-ai workflow plan-append --kind mergePlan`. When a missed cluster overlaps an
existing merge, update that existing entry with `--replace-index` so it covers
all merged `clusterIndices`. Run this command again after repairing every
reported cluster.

On success, the command writes `findings.json` and emits `outputPath`,
`findingCount`, `mergedCount`, `carriedOverCount`, `candidateClusterCount`, and
`keptSeparateCount`. Do not continue with incomplete adjudication.
