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

# Stage 2: write a private outcome draft

Write one UTF-8 JSON draft to `OUTCOME_DRAFT_PATH` with the native file-writing
tool. Never edit `merge-plan.json` and never invoke a plan writer.

For a same-cause merge, create a `merge` outcome. Use `clusterIndices` for every
cluster that the same merged claim resolves, `sourceFindingIds` for the exact
findings merged, and `findingPath` for the merged finding written under
`MERGED_OUTPUT_DIR`. Preserve every source location in `impactedLocations`; a
path-only location represents the whole file. When one cluster splits into
separate merges, write compatible, disjoint merge outcomes for the same
cluster. This private draft may contain an `outcomes` array when one cluster
requires more than one outcome.

For findings that remain distinct, create one `keep-separate` outcome with the
single assigned `clusterIndices` value, the exact cluster `findingIds`, and a
nonempty reason.

When an overlapping cluster belongs in the same merge as existing outcome
material reviewed by the orchestrator, list every relevant `clusterIndices`
value in one merge outcome. Report an overlap that requires coordinator
reconciliation instead of mutating another cluster's draft.

# Stage 3: return the draft

Validate the draft through the outcome contract in
`data-guides/finding-plans.md`, then return `OUTCOME_DRAFT_PATH` and a concise
diagnostic. Do not create app sessions, delegate, advance Phase 3, consolidate
findings, or write shared workflow state.
