```text
ss-ai workflow enqueue-writeup --queue-path "{{FILE_GROUP_QUEUE}}" --artifact-path "{{ARTIFACT_PATH}}" --group-id "{{GROUP_ID}}" --assessment-path "{{ASSESSMENT_PATH}}" {{WRITEUP_ID_ARGUMENT}}
```

| Placeholder | Description |
| --- | --- |
| `FILE_GROUP_QUEUE` | Absolute private file-group journal path. |
| `ARTIFACT_PATH` | Absolute reviewer finding-artifact path. |
| `GROUP_ID` | Completed group that owns the repaired or clarified assessment. |
| `ASSESSMENT_PATH` | UTF-8 file containing the nonblank free-form assessment text. |
| `WRITEUP_ID_ARGUMENT` | For clarification, `--writeup-id "{{WRITEUP_ID}}"`; omit it to enqueue a new completed-group repair. |

Without `--writeup-id`, use this command when targeted reassessment of a
completed group detects another finding. This Phase 2B repair reopens
`detectionStatus` through the assessment command; after every repair assessment
and enqueue write finishes, run `complete-review-detection.md` again.

With `--writeup-id`, use this command only for Phase 2C insufficient-evidence
clarification. It preserves `detectionStatus: "complete"` and replaces the
assessment for a still-pending writeup. If an earlier writeup publication
published its artifact receipt but stopped before updating the journal, the
command reconciles that existing receipt instead of creating a fresh identity.
A materialized writeup cannot be clarified.

The JSON result names the durable `writeupId`, group, status, and finding
identifier. For Phase 2B repair (without `--writeup-id`), defer writeup
dispatch until Phase 2C after running `complete-review-detection.md`. For
Phase 2C clarification (with `--writeup-id`), dispatch a fresh
`ss-review-writeup` task only when the returned `status` is `"pending"`.
