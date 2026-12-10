# Review coverage records

Paths in this guide are relative to the skill root. The `fileGroupJournal`
schema uses version 5 and contains `assessment`, `pendingWriteups`,
`repairWriteupIds`, and `assignedGroupIds` records. `assignedGroupIds` names
the complete private queue owned by that journal. Every reviewed file
has an `assessment` in its worker's file-group journal:

```json
{
  "groupId": "group-001",
  "path": "C:\\repo\\src\\example.rs",
  "disposition": "excluded",
  "scope": "The focus area's declared scope is published PowerShell scripts.",
  "reason": "This file is a Rust source file."
}
```

Use `reviewed` only after analysis of the requested scope with enough context.
Diffs, targeted reads, and structured-data queries can satisfy this declaration;
whole-file reads are optional. For reviewed files, `scope`
and `reason` may be empty strings. Excluded files require both strings to be
nonblank. The path must match an inventory member exactly, including a deleted
file's pre-change path. Normal processing uses one `assessmentBatch` per claimed
group through `pwsh-calls/record-assessment-batch.md`:

```json
{
  "schemaVersion": 2,
  "snapshot": {
    "inventorySha256": "COPY THE CLAIM'S INVENTORY DIGEST",
    "fileGroupsSha256": "COPY THE CLAIM'S GROUPED INVENTORY DIGEST"
  },
  "groupId": "group-001",
  "assessments": [],
  "findingIds": [],
  "pendingFindings": []
}
```

Replace the illustrative digest strings with the exact uppercase SHA-256 values
from the claim's `snapshot`. `assessments` is an array of the `assessment` records
above. It covers every group file not already assessed in the journal; an empty
array is valid only when all files already have records. `findingIds` contains only findings already durable before this batch, including
retained findings from an interrupted attempt, or `[]` for none. `pendingFindings`
contains one nonblank free-form `assessment` object for each newly detected
finding. The `ss-review-worker` performs detection and eligibility; it does
not author finding JSON or wait for a nested writeup child.

On initial completion, the batch must omit every already-recorded path,
including identical assessments. Only the completed-group retry path accepts
repeated assessments; targeted repairs use the per-file command.

The batch validates inputs once and atomically commits assessments, completion,
durable pending writeups, and a `batchReceipt` containing the group ID, canonical
batch digest, artifact path, finding IDs, and allocated `writeupIds`. Identical
retries return the original writeup identifiers without allocating new ones.
Partial batches,
duplicate paths, conflicting retries, or stale inventory identities are errors.
Findings remain in their existing artifacts and are never rewritten by a batch.
The journal's optional `snapshot` and `batchReceipts` fields allow per-file
recovery of unbound journals; batch completion requires a bound snapshot.
`pendingWriteups` retains `{ writeupId, groupId, assessment, status,
findingId }`; `status: "pending"` has a null finding ID and
`status: "materialized"` names the durable finding. `repairWriteupIds`
identifies writeups added after group completion by targeted repair.

The reviewer `findingArtifact` uses schema version 2 and owns
`writeupReceipts` entries of `{ writeupId, findingId, contentSha256 }`.
Materialization is crash-safe: the same writeup and identical content recover
the original receipt and identifier, while different content conflicts.
Completion requires a one-to-one mapping between journal writeup identifiers
and artifact receipts/findings, with every pending writeup materialized.

`reviewWork` schema version 2 defines the immutable manifest and
`reviewAssignment` its entries. Every assignment requires `focusAreaId`,
`shardIndex`, `shardCount`, and `assignedGroupIds`. Pending, non-excluded

`worker-document` defaults to a 16 KiB serialized response budget. Retry only a
truncated page at the same cursor with a smaller `--max-bytes`. Native commands
also use a 16 KiB output envelope and may return
`{"delivery":"file","path":...}`; read that path in bounded `view_range`
chunks or with `grep`, never by rerunning the command or shell-reading it.
Write JSON with whichever native file-writing tool is available (`create` or
`apply_patch`, using `*** Add File` for a new file) and pass paths to native
commands.

Pending-writeup listing is paginated: continue `--after nextAfter` with the
same positive `--limit` until `complete: true`, then materialize every pending
identifier. Pending, non-excluded
groups are distributed in balanced shards; wholly excluded groups belong to
shard 1. A focus area with `M <= max_groups_per_reviewer`, including `M == 0`,
uses one `focus-NNN` entry with shard index and count `1`. The default cap is
`1`; the normal path therefore assigns one pending group to each reviewer.
Custom agents are `ss-review-worker` for detection, `ss-review-writeup` for
finding formatting, and `ss-review-prep` for preparation and phases 3-5. A
larger focus area
uses independent `focus-NNN-p01` through `focus-NNN-pKK` entries, where
`K = ceil(M / max_groups_per_reviewer)`.
Predispatch preparation binds the repository root, inventory digests, and focus
contents, then expands shared path-exclusion proofs into ordinary assessments.
`dispatch: "excluded"` has a complete, empty artifact and a fully completed
journal but no dispatched worker. `dispatch: "review"` retains work even when
its eventual findings are empty. An open/missing artifact or outstanding claim
is incomplete; it is never completed-empty. A journal's non-null `failure`
records the reported reason for failed work, distinct from ordinary incomplete
work. The orchestrator writes it through `pwsh-calls/record-worker-failure.md`
only after the worker stops. Claims and completion are blocked until validated
resume clears the marker. Null or absent `failure` means no reported failure,
not completion.
The final gate rechecks excluded assignments against the bound focus metadata.

Group completion requires an assessment for every member. Resume and the final
coverage gate validate assessments against the immutable inventory. Use
`pwsh-calls/record-file-assessment.md` for targeted repair; it replaces only the
named file's assessment. Repair can
replace completed files' assessments without resetting the journal. Commands can
verify recorded coverage and evidence presence, not the truth of an analysis
declaration or scope judgment. Keep freeform recovery notes in Markdown, with a
pointer to the journal rather than duplicated exclusion records.
