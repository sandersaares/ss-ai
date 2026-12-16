# Stage 1: adjudicate the assigned cluster

Adjudicate only the one cluster named by `CLUSTER_INDEX`. Read its full records
through the supplied `pwsh-calls/read-cluster-findings.md` recipe, using
`REVIEWER_DIRECTORY`, `CANDIDATES_PATH`, and `CLUSTER_INDEX`. Never enumerate or
grep reviewer finding artifacts. The reviewer identifiers and finding IDs in
the `CLUSTER_FINDING_IDS` binding and validated artifact table are the expected
ownership boundary for that read.

Treat findings as duplicates only when they share the same root cause and
recommended action. A shared file, helper, guideline, symptom, or impacted path
alone is not sufficient. Preserve materially different remedies and claims as
separate findings.

Keep publication destinations separate. Never merge or group an existing-thread
follow-up finding with a finding that publishes as a new comment, or with a
finding that targets a different thread or opening comment. Split a candidate
cluster at any destination boundary and keep the resulting concerns separate.

# Stage 2: write a private outcome draft

Write one UTF-8 JSON `MergeClusterOutcomeFile` v1 draft to
`OUTCOME_DRAFT_PATH` with the native file-writing tool. Never edit
`merge-plan.json` and never invoke a plan writer. Copy the authoritative
`CANDIDATES_PATH` and `MERGE_CANDIDATES_SHA256` bindings exactly, and bind the
assigned cluster through `clusterIndices`.

The complete envelope has this shape:

```json
{
  "schemaVersion": 1,
  "mergeCandidatesPath": "<CANDIDATES_PATH>",
  "mergeCandidatesSha256": "<MERGE_CANDIDATES_SHA256>",
  "clusterIndices": [<CLUSTER_INDEX>],
  "outcomes": [
    {
      "decision": "merge or keep-separate",
      "...": "typed fields for the selected outcome"
    }
  ]
}
```

For a same-cause merge, create a `merge` outcome. Include only the assigned
`<CLUSTER_INDEX>` in `clusterIndices`, use `sourceFindingIds` for the exact
findings merged, and use `findingPath` for the merged finding written under
`MERGED_OUTPUT_DIR`. Preserve every source location in `impactedLocations`; a
path-only location represents the whole file. The merge must contain only
findings with the same publication destination. When one cluster splits into
separate merges, write compatible, disjoint merge outcomes for the assigned
cluster. This private draft may contain an `outcomes` array when one cluster
requires more than one outcome.

For findings that remain distinct, create one `keep-separate` outcome with the
single assigned `clusterIndices` value, the exact cluster `findingIds`, and a
nonempty reason.

Report cross-cluster overlaps in `rationale` or other notes for coordinator
reconciliation. Do not include another cluster's index in `clusterIndices` or
mutate another cluster's draft.

# Stage 3: return the draft

Validate the complete envelope through
`pwsh-calls/validate-workflow-input.md --kind merge-cluster-outcome` and the
outcome contract in `data-guides/finding-plans.md`. Return
`OUTCOME_DRAFT_PATH` and a concise diagnostic only after validation succeeds.
Do not create app sessions, delegate, advance Phase 3, consolidate findings, or
write shared workflow state.
