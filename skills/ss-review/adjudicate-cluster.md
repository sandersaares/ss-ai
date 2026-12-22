# Stage 1: adjudicate the assigned clusters

Adjudicate exactly the cluster indices named by `CLUSTER_INDICES`. Read their
complete records through the supplied [`pwsh-calls/read-cluster-findings.md`](pwsh-calls/read-cluster-findings.md)
recipe. Do not enumerate or grep reviewer artifacts.

Treat findings as duplicates only when they share the same root cause and
recommended action. Preserve different remedies and claims as separate
findings. Merge only findings with the same publication destination. Never
combine a new comment with an existing-thread follow-up, or follow-ups that
target different threads or opening comments.

# Stage 2: write a private merge-only output

Write one UTF-8 JSON file to `OUTCOME_DRAFT_PATH` with the native file-writing
tool:

<!-- contract: schemas/workflow-data.schema.json#/$defs/mergeClusterOutcomeFile -->
```json
{
  "merges": []
}
```

An explicit empty array means that all findings in the assigned unit remain
separate. Do not replace it with prose, a missing file, or a negative-decision
record.

For each actual merge, append one record with `clusterIndices`,
`sourceFindingIds`, and `findingPath`:

<!-- contract: schemas/workflow-data.schema.json#/$defs/mergeClusterOutcomeFile -->
```json
{
  "merges": [
    {
      "clusterIndices": [0],
      "sourceFindingIds": ["finding-a", "finding-b"],
      "findingPath": "/absolute/path/to/merged-finding.json"
    }
  ]
}
```

Use only assigned `CLUSTER_INDICES`, and require every source finding to belong
to the claimed candidate clusters. Use disjoint source finding IDs across all
merge records. Write each merged finding under `MERGED_OUTPUT_DIR` and preserve
every source location in `impactedLocations`. A path-only location represents
the whole file.

Do not edit `merge-plan.json` and do not invoke a plan writer. The sibling
immutable assignment validates the output authority and destination against
the captured review context.

# Stage 3: return the output

Return `OUTCOME_DRAFT_PATH` and a concise diagnostic. Do not create sessions,
delegate, consolidate findings, or write shared workflow state.
