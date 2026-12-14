# Review coverage records

Paths in this guide are relative to the skill root. The `fileGroupJournal`
schema uses version 6 and contains `detectionStatus`, `assessment`, `pendingWriteups`,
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

The reviewer `findingArtifact` uses schema version 3 and owns
`writeupReceipts` entries of `{ writeupId, findingId, contentSha256 }`.
Materialization is crash-safe: the same writeup and identical content recover
the original receipt and identifier, while different content conflicts.
The artifact has no `status`. Phase 2B completion signs off
`detectionStatus: "complete"` on the shard whether pending writeups exist or
not. Phase 2C publication is replayable across two files: the receipt and
finding are published first, then the journal writeup becomes `materialized`.
An interruption between those publications is recoverable by replay but fails
the Phase 3 writeup gate until reconciled.

`reviewWork` schema version 3 defines the immutable manifest and
`reviewAssignment` its entries. Every assignment requires `focusAreaId`,
`shardIndex`, `shardCount`, and `assignedGroupIds`. Pending, non-excluded
groups come from `relevant: true` decisions in
`review-work/filter-decisions.json`, which is the copied and hash-bound sealed
precursor handoff.

The `focusAreas` coordinator queue uses schema version 2 with `items` and
`claimed`. `prepare-next-reviewers` persists a deterministic `attemptName`,
absolute attempt directory, absolute assignment path, and claim time before it
returns the batch. `next-review-item` retains that single-item contract and
records null attempt fields. Replacement review preparation updates the
existing reviewer claim in place. An orchestrator treats active and uncertain
claims as slot reservations and reconciles ambiguous launches by attempt name
before preparing a replacement.

`worker-document` defaults to a 16 KiB serialized response budget. Retry only a
truncated page at the same cursor with a smaller `--max-bytes`. Native commands
also use a 16 KiB output envelope and may return
`{"delivery":"file","path":...}`; read that path in bounded `view_range`
chunks or with `grep`, never by rerunning the command or shell-reading it.
Write JSON with whichever native file-writing tool is available (`create` or
`apply_patch`, using `*** Add File` for a new file) and pass paths to native
commands.

Pending-writeup listing retains its private-queue mode: continue
`--queue-path ... --after nextAfter` with the same positive `--limit` until
`complete: true`. Manifest mode accepts `--manifest-path`, optionally narrows
to repeated `--reviewer-id`, and paginates stable
`writeup:<reviewerId>:<writeupId>` cursors. Whole-manifest mode is also the
Phase 2B detection-signoff barrier; shard mode checks only the selected
reviewer's signoff. There is no reviewer sealing pass.
Pending, non-excluded
groups are distributed in balanced shards; wholly excluded groups belong to
shard 1. A focus area with `M <= max_groups_per_reviewer`, including `M == 0`,
uses one `focus-NNN` entry with shard index and count `1`. The default cap is
`2`; the normal path therefore assigns at most two pending groups to each
reviewer.
Custom agents are `ss-review-worker` for detection, `ss-review-writeup` for
finding formatting, `ss-review-prep-nested` for the Phase 1 focus-area
preparation owner, and `ss-review-prep` for all other preparation, every
focus-area leaf task, and phases 3-5. A larger focus area
uses independent `focus-NNN-p01` through `focus-NNN-pKK` entries, where
`K = ceil(M / max_groups_per_reviewer)`.
Predispatch preparation copies the immutable semantic-filter decisions. A
whole-group precursor exclusion becomes an ordinary completed assessment only
for that focus-area/group pair; its scope and reason identify the precursor
matrix decision. This differs from a review worker's per-file scope exclusion:
inside every selected group, the worker must still inspect the focus-area
guidance and establish the file-level exclusion itself when it does not apply.

`dispatch: "excluded"` has an empty artifact and a fully completed,
detection-complete journal but no dispatched worker. If every focus area is
excluded,
`focus-areas.json` is empty and dispatch count is zero; validation and delivery
still complete with zero findings. `dispatch: "review"` retains work even when
its eventual findings are empty. An open/missing artifact or outstanding claim
is incomplete; it is never completed-empty. A journal's non-null `failure`
records the reported reason for failed work, distinct from ordinary incomplete
work. The orchestrator writes it through `pwsh-calls/record-worker-failure.md`
only after the worker stops. Claims and completion are blocked until validated
resume clears the marker. Null or absent `failure` means no reported failure,
not completion.
`validate-review-work --phase detection` is the whole-manifest Phase 2B
barrier; it permits pending writeups. `--phase writeups` adds one-to-one
receipt and finding validation and is the Phase 3 entry gate. The
`finding-index` and `consolidate-findings` review commands enforce that writeup
gate through `--manifest-path`.

The final gate verifies precursor-excluded groups and focus areas only against
the immutable copied filter decisions. It validates worker-authored per-file
repairs only for selected groups.

Group completion requires an assessment for every member. Resume and the final
coverage gate validate assessments against the immutable inventory. Use
`pwsh-calls/record-file-assessment.md` for targeted repair; it replaces only the
named file's assessment. Repair can
replace completed files' assessments without resetting the journal. Commands can
verify recorded coverage and evidence presence, not the truth of an analysis
declaration or scope judgment. Precursor repairs occur before sealing and use
the filter recovery commands; targeted per-file journal repair does not mutate
the sealed decision matrix. Keep freeform recovery notes in Markdown, with a
pointer to the journal rather than duplicated exclusion records.
