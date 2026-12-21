# Audit records

Paths in this guide are relative to the skill root. Persisted audit and
merge-approval records use `schemaVersion: 1`; transient classification shard
decisions omit it.

Preserve each verbatim feedback fragment in a text file, then use
[`pwsh-calls/record-audit-feedback.md`](../pwsh-calls/record-audit-feedback.md). The tool appends an `auditFeedback` record
containing `responseId`, `findingId`, and `text`. Reuse a response ID only when
retrying the same human response; a new response needs a new ID. The pair of
response and finding IDs is unique. Unknown finding IDs are rejected.
The decision command loads feedback with `--audit-feedback-path`, preserving arrival
order without inline shell interpolation. Clarification feedback is not a verdict.

Use [`pwsh-calls/record-merge-approval.md`](../pwsh-calls/record-merge-approval.md) for a user's merge decision. The
`mergeApproval` record contains `pullRequestUrl`, boolean `approveMerge`, and
`approvedSourceCommit`, selected directly from the supplied capture. Publication
takes `--merge-approval-path`, validates the record and its PR/commit binding, and
derives the approval flag itself. Omit the path only when there is no applicable
merge decision; do not use omission to recover from a malformed or stale approval.
A false decision continues to mean no approval when commits move; only true
approval requires an exact source-commit match.

Carry-forward takes both old and refreshed captures. It preserves only an
existing true decision bound to the old capture; it never creates an approval
from missing or false state. The orchestrator must first establish that freshness
revalidation leaves `auditFindingIds` empty, after recording any findings that
need renewed audit under the workflow's freshness rules. Commit movement alone
does not require another user decision. A nonempty audit list requires a fresh
merge decision instead of carry-forward.

## Phase 5 classification records

`classificationActivePass` (`classification-shards/active-pass.json`) names the
currently active classification pass. It binds the pass number and identifier
to one `manifestPath`, its `manifestSha256`, and the target
`decisionsPath`. Preparing a new pass atomically replaces this record and
retires the previous pass.

`classificationShardManifest`
(`classification-shards/pass-NNN/manifest.json`) binds every Phase 5 input. It
contains the consolidated artifact, review-work manifest, active scope,
optional checked capture, and each used focus-area snapshot with its path and
SHA-256 digest. Schema version 3 separately binds the historical review-work
scope and records the canonical session state plus verified source kind, root,
generation, and pinned commit. `usedFocusAreaPaths` is the deduplicated manifest-ordered list
of unique reviewed focus-area snapshots; `inputs.focusAreas` contains the same
paths with their digests. Multiple reviewer shards may share one focus-area
path, and reviewed focus areas with zero findings remain in the list.

The manifest records the pass limits, completion state, remaining and audit
finding identifiers, and disjoint `classificationShard` records. Each shard
binds a payload digest, serialized byte size, maximum line size, immutable input
path, and private output directory. A complete manifest has no shards. An
`classificationShardInput` is a pretty-printed envelope containing
`shardId`, `findingIds`, and the complete corresponding
finding objects plus the deterministic manifest fields.

Workers write `{ "decisions": [...] }` plans to their exact private
`outputPath`. They never write the
decision journal. Transient shard decisions omit `schemaVersion` and feedback.
A shard-aware `plan-write` accepts only policy classifications
with non-empty trimmed reasons. Exact coverage is required unless the
coordinator explicitly permits a nonempty partial subset for a confirmed
stopped worker.

The coordinator aggregates every validated shard in one operation. Under the
retained source, active-pass, and journal locks, aggregation verifies that the
pass remains active, that the manifest and every bound input still match, and
that the plan belongs to the exact shard staging path. It rejects foreign,
missing, duplicate, feedback-bearing, or non-policy decisions and rejects an
empty or foreign partial subset. Exact retries report `replayed` identifiers
without appending duplicates; any conflicting existing verdict or superseded
history aborts the complete commit.

Shard-mode commits append coordinator-supplied `recordedUtc` values to the
decision journal. The response separates newly `recorded` identifiers from
idempotent `replayed` identifiers so the coordinator can detect a pass that
made no net progress. Non-shard Phase 6 and Phase 7 calls retain the existing
behavior, including optional `reason` and direct Phase 6 return.
