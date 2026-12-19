```text
ss-ai workflow complete-review-batch --queue-path "{{FILE_GROUP_QUEUE}}" --inventory-path "{{FILE_INVENTORY}}" --file-groups-path "{{FILE_GROUPS}}" --artifact-path "{{ARTIFACT_PATH}}" --batch-path "{{BATCH_PATH}}" --diagnostics-path "{{INPUT_DIAGNOSTICS}}" --claim-next --complete-when-exhausted
```

| Placeholder | Value |
| --- | --- |
| `FILE_GROUP_QUEUE` | Worker's private journal path. |
| `FILE_INVENTORY` | Immutable inventory snapshot supplied by the orchestrator. |
| `FILE_GROUPS` | Immutable grouped inventory snapshot supplied by the orchestrator. |
| `ARTIFACT_PATH` | This worker's finding artifact returned by initialization. |
| `BATCH_PATH` | Absolute draft path following the `assessmentBatch` contract in `data-guides/review-coverage.md`, included in the assignment's `workflowData` document. |
| `INPUT_DIAGNOSTICS` | Absolute `input-diagnostics.json` in the validated worker attempt directory. |

Run once after finishing the claimed group. Use whichever native file-writing
tool is available (`create` or `apply_patch`, using `*** Add File` for a new
file) to write the complete JSON draft at `BATCH_PATH`, then pass only that
path. Do not build it with shell file I/O or inline JSON escaping. Copy the
claim's exact `groupId` into the draft. Supply assessments
for every file not already assessed in the journal. Put every newly detected
finding's complete free-form assessment as a string in `pendingFindings`; use
`[]` when there are none. Omit `schemaVersion`; native ingestion stamps
persisted journal metadata. `findingIds` contains only findings already durably persisted
before the batch, normally `[]` after this decoupled writeup flow. Do not repeat automatically
prepared exclusions or change their evidence.
Initial completion rejects every already-recorded path, even if the supplied
assessment is identical. Use `record-file-assessment.md` for assigned repairs.

Success emits `groupId`, `alreadyComplete`, `assessmentCount`,
`remainingCount`, `writeupIds`, `detectionCompleted`, and `next`. All assessments,
pending writeup creation, completion, and the next claim share one operation;
there is no separate group-completion or next-group call. Continue with the
returned next claim. Identical retries return the original writeup identifiers
and reflect the live queue state. When `--complete-when-exhausted` reaches an exhausted private queue, the same
operation signs off Phase 2B with `detectionStatus: "complete"` and emits
`detectionCompleted: true`, whether the shard has no pending writeups or has
writeups awaiting Phase 2C materialization. That terminal transition also records
`completedAtUtc` in the attempt diagnostics when the file is writable.
Partial batches, duplicate or already-recorded paths, conflicting retries, and missing findings
are errors. Repair the draft and retry; never reset
the journal or substitute an error for exhaustion. The command checks persisted
coverage, not the truth of the reviewer's analysis.

If the command returns `{"delivery":"file","path":...}`, read that path with
`view` in bounded `view_range` chunks or `grep`; do not rerun the command or use
shell file I/O.
